//! Subscribe links (ADR 0039): a link connection's entries as an ICS feed
//! any calendar app can subscribe to, read-only.
//!
//! The feeds have their own listener ([`serve`], `calendars.feeds`), which
//! may face the internet, so it is built for that:
//!
//! - **TLS** on any address but loopback and the tailnet: a certificate
//!   from Let's Encrypt, got and renewed by the hub itself (TLS-ALPN-01 on
//!   port 443, no other port or proxy needed), or one from PEM files.
//! - **One route**: `GET /ics/<token>.ics`. Everything else, an unknown
//!   token, and a connection that is gone or broken are the same plain 404.
//! - **The token is the only secret**: 192 random bits, kept only as a
//!   hash, never logged.
//! - **Limits**, before TLS: connections at once ([`MAX_CONNECTIONS`]),
//!   the handshake ([`HANDSHAKE`]) and a connection's whole life
//!   ([`CONNECTION_LIFETIME`]), so a client that never speaks holds
//!   nothing for long. Then per request: requests per minute per address
//!   (429; a hard cap on the addresses remembered), requests at once
//!   (503) and a time limit.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path as FsPath;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use atrium_core::api::meeting_ref;
use atrium_core::config::FeedsConfig;
use atrium_core::model::{Event, EventKind};
use atrium_google::convert;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum_server::accept::{Accept, DefaultAcceptor};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::Calendars;
use super::connections::{Connection, Target, details};
use crate::db;
use crate::meetings::MeetingFilter;

/// Requests served at once; more get 503.
const MAX_CONCURRENT: usize = 32;
/// The longest one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Connections open at once (TLS or not); more are closed at once.
pub const MAX_CONNECTIONS: usize = 256;
/// The longest a TLS handshake (or Let's Encrypt's check) may take.
pub const HANDSHAKE: Duration = Duration::from_secs(10);
/// The longest a connection may stay open, idle or not.
pub const CONNECTION_LIFETIME: Duration = Duration::from_secs(60);
/// Addresses the rate limit remembers at most; when it is full of
/// addresses seen this minute, new ones are refused.
const MAX_TRACKED: usize = 10_000;
const WINDOW: Duration = Duration::from_secs(60);

/// A fixed one-minute window per address (an IPv6 address counts by its
/// /64, which one client usually has whole).
struct Limiter {
    per_minute: u32,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    by_ip: HashMap<IpAddr, (Instant, u32)>,
    pruned: Option<Instant>,
}

fn client(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
        v4 => v4,
    }
}

impl Limiter {
    fn allow(&self, ip: IpAddr, now: Instant) -> bool {
        let ip = client(ip);
        let mut seen = self.seen.lock().expect("limiter lock");
        if !seen.by_ip.contains_key(&ip) && seen.by_ip.len() >= MAX_TRACKED {
            // Drop expired addresses at most once a second; if all are
            // current, refuse newcomers rather than grow.
            if seen
                .pruned
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
            {
                seen.by_ip
                    .retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
                seen.pruned = Some(now);
            }
            if seen.by_ip.len() >= MAX_TRACKED {
                return false;
            }
        }
        let (start, count) = seen.by_ip.entry(ip).or_insert((now, 0));
        if now.duration_since(*start) >= WINDOW {
            *start = now;
            *count = 0;
        }
        *count = count.saturating_add(1);
        *count <= self.per_minute
    }
}

/// A connection with a slot and a deadline: reads and writes fail once
/// its life is up, and the slot is freed when it closes.
pub struct Guarded<S> {
    inner: S,
    deadline: Pin<Box<tokio::time::Sleep>>,
    _slot: OwnedSemaphorePermit,
}

impl<S> Guarded<S> {
    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.deadline.as_mut().poll(cx).is_ready()
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "connection lifetime over")
}

impl<S: AsyncRead + Unpin> AsyncRead for Guarded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.expired(cx) {
            return Poll::Ready(Err(timed_out()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guarded<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.expired(cx) {
            return Poll::Ready(Err(timed_out()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Wraps an acceptor (plain, TLS or Let's Encrypt): takes a connection
/// slot and starts the connection's deadline before anything is read, and
/// bounds the handshake.
#[derive(Clone)]
pub struct Limited<A> {
    inner: A,
    slots: Arc<Semaphore>,
    handshake: Duration,
    lifetime: Duration,
}

impl<A> Limited<A> {
    pub fn new(inner: A) -> Self {
        Self {
            inner,
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            handshake: HANDSHAKE,
            lifetime: CONNECTION_LIFETIME,
        }
    }
}

impl<I, S, A> Accept<I, S> for Limited<A>
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    S: Send + 'static,
    A: Accept<Guarded<I>, S> + Clone + Send + Sync + 'static,
    A::Future: Send,
    A::Stream: Send + 'static,
    A::Service: Send + 'static,
{
    type Stream = A::Stream;
    type Service = A::Service;
    type Future = Pin<Box<dyn Future<Output = io::Result<(A::Stream, A::Service)>> + Send>>;

    fn accept(&self, stream: I, service: S) -> Self::Future {
        let slot = self.slots.clone().try_acquire_owned();
        let (inner, handshake, lifetime) = (self.inner.clone(), self.handshake, self.lifetime);
        Box::pin(async move {
            let slot = slot.map_err(|_| io::Error::other("too many connections"))?;
            let guarded = Guarded {
                inner: stream,
                deadline: Box::pin(tokio::time::sleep(lifetime)),
                _slot: slot,
            };
            tokio::time::timeout(handshake, inner.accept(guarded, service))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "handshake too slow"))?
        })
    }
}

#[derive(Clone)]
struct Feeds {
    cals: Arc<Calendars>,
    limiter: Arc<Limiter>,
    slots: Arc<Semaphore>,
    tls: bool,
}

/// The feed listener's routes, `per_minute` requests per address.
pub fn router(cals: Arc<Calendars>, per_minute: u32, tls: bool) -> Router {
    let state = Feeds {
        cals,
        limiter: Arc::new(Limiter {
            per_minute,
            seen: Mutex::new(Seen::default()),
        }),
        slots: Arc::new(Semaphore::new(MAX_CONCURRENT)),
        tls,
    };
    Router::new()
        .route("/ics/{file}", get(feed))
        .fallback(|| async { not_found() })
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// Rate limit, concurrency limit, time limit and headers for every request.
async fn guard(State(f): State<Feeds>, req: Request, next: Next) -> Response {
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    let mut res = match ip {
        Some(ip) if !f.limiter.allow(ip, Instant::now()) => {
            let mut r = (StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
            r
        }
        _ => match f.slots.clone().try_acquire_owned() {
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "busy").into_response(),
            Ok(_slot) => match tokio::time::timeout(REQUEST_TIMEOUT, next.run(req)).await {
                Ok(r) => r,
                Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "try again later").into_response(),
            },
        },
    };
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    if f.tls {
        h.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}

async fn feed(State(f): State<Feeds>, Path(file): Path<String>) -> Response {
    let Some(token) = file.strip_suffix(".ics") else {
        return not_found();
    };
    if token.len() < 20 || token.len() > 64 {
        return not_found();
    }
    let cals = f.cals;
    let (cache, t) = (cals.cache().clone(), token.to_owned());
    let Ok(Some(id)) = db::blocking(move || cache.feed_connection(&t)).await else {
        return not_found();
    };
    let Some(c) = cals
        .connection(&id)
        .filter(|c| c.target == Some(Target::Link))
    else {
        return not_found();
    };
    match cals.feed_text(&c).await {
        Ok(text) => (
            [
                (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
                (header::CACHE_CONTROL, "private, max-age=300"),
            ],
            text,
        )
            .into_response(),
        Err(e) => {
            tracing::warn!(connection = %c.name, error = %format!("{e:#}"), "feed failed");
            (StatusCode::SERVICE_UNAVAILABLE, "try again later").into_response()
        }
    }
}

/// Serves the feeds until the process ends: plain on loopback or the
/// tailnet, TLS otherwise (the config refuses a public listener without
/// it). Let's Encrypt state is kept under `data_dir/acme`.
pub async fn serve(
    cfg: FeedsConfig,
    data_dir: &FsPath,
    cals: Arc<Calendars>,
) -> anyhow::Result<()> {
    let app = router(cals, cfg.rate_per_minute, cfg.tls.is_some())
        .into_make_service_with_connect_info::<SocketAddr>();
    let Some(tls) = &cfg.tls else {
        tracing::info!(addr = %cfg.bind, "subscribe links listening");
        axum_server::bind(cfg.bind)
            .acceptor(Limited::new(DefaultAcceptor::new()))
            .serve(app)
            .await?;
        return Ok(());
    };
    // The process-wide TLS implementation (the hub's is aws-lc-rs).
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    if let Some(domain) = &tls.acme_domain {
        let mut state = rustls_acme::AcmeConfig::new([domain.clone()])
            .contact(tls.acme_contact.iter().map(|c| format!("mailto:{c}")))
            .cache(rustls_acme::caches::DirCache::new(data_dir.join("acme")))
            .directory_lets_encrypt(!tls.acme_staging)
            .state();
        let acceptor = state.axum_acceptor(state.default_rustls_config());
        tokio::spawn(async move {
            while let Some(r) = state.next().await {
                match r {
                    Ok(ok) => tracing::info!(event = ?ok, "subscribe links: certificate"),
                    Err(e) => tracing::warn!(error = %e, "subscribe links: certificate"),
                }
            }
        });
        tracing::info!(addr = %cfg.bind, %domain, "subscribe links listening (TLS, Let's Encrypt)");
        axum_server::bind(cfg.bind)
            .acceptor(Limited::new(acceptor))
            .serve(app)
            .await?;
        return Ok(());
    }
    let (Some(cert), Some(key)) = (&tls.cert, &tls.key) else {
        anyhow::bail!("feeds.tls needs acme_domain, or cert and key");
    };
    let rustls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
    tracing::info!(addr = %cfg.bind, "subscribe links listening (TLS)");
    let acceptor = axum_server::tls_rustls::RustlsAcceptor::new(rustls);
    axum_server::bind(cfg.bind)
        .acceptor(Limited::new(acceptor))
        .serve(app)
        .await?;
    Ok(())
}

impl Calendars {
    /// A link connection's feed as ICS text.
    pub async fn feed_text(&self, c: &Connection) -> anyhow::Result<String> {
        let now = Utc::now();
        let filter = MeetingFilter {
            accounts: c.accounts.clone(),
            ends_after: Some(now - chrono::TimeDelta::days(i64::from(c.past_days))),
            starts_before: Some(now + chrono::TimeDelta::days(i64::from(c.future_days))),
            containers: if c.calendars.is_empty() {
                self.notion.connector().event_containers()
            } else {
                c.calendars.clone()
            },
            ..MeetingFilter::default()
        };
        let cache = self.cache.clone();
        let (events, _) = db::blocking(move || cache.query(&filter)).await?;
        let reg = self.registry();
        let wanted: Vec<(Event, Vec<String>)> = events
            .into_iter()
            .filter(|e| c.wants(e))
            .map(|e| {
                let d = details(&reg, &e);
                (e, d)
            })
            .collect();
        Ok(render(&c.id, &c.name, &wanted, now))
    }
}

/// Escapes a TEXT value (RFC 5545 3.3.11).
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Folds a content line at 75 octets, never inside a character.
fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for ch in line.chars() {
        let n = ch.len_utf8();
        if width + n > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += n;
    }
    out.push_str("\r\n");
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// The ICS text for `events` (each with its description lines).
pub fn render(
    connection: &str,
    name: &str,
    events: &[(Event, Vec<String>)],
    now: DateTime<Utc>,
) -> String {
    let mut out = String::new();
    let mut line = |l: String| fold(&l, &mut out);
    line("BEGIN:VCALENDAR".into());
    line("VERSION:2.0".into());
    line("PRODID:-//Atrium//Calendar connections//EN".into());
    line("CALSCALE:GREGORIAN".into());
    line("METHOD:PUBLISH".into());
    line(format!("X-WR-CALNAME:{}", escape(name)));
    line("REFRESH-INTERVAL;VALUE=DURATION:PT15M".into());
    line("X-PUBLISHED-TTL:PT15M".into());
    for (e, details) in events {
        let source = meeting_ref(&e.source);
        line("BEGIN:VEVENT".into());
        line(format!(
            "UID:{}@atrium",
            convert::connection_id(connection, &source)
        ));
        line(format!("DTSTAMP:{}", stamp(now)));
        line(format!("LAST-MODIFIED:{}", stamp(e.updated_at)));
        if e.all_day {
            line(format!("DTSTART;VALUE=DATE:{}", e.start.format("%Y%m%d")));
            line(format!("DTEND;VALUE=DATE:{}", e.end.format("%Y%m%d")));
        } else {
            line(format!("DTSTART:{}", stamp(e.start)));
            line(format!("DTEND:{}", stamp(e.end)));
        }
        line(format!("SUMMARY:{}", escape(&e.title)));
        if let Some(l) = &e.location {
            line(format!("LOCATION:{}", escape(l)));
        }
        let mut lines = details.clone();
        if let Some(u) = &e.url {
            lines.push(format!("Notion: {u}"));
        }
        lines.push("From Atrium; change it in Notion.".into());
        line(format!("DESCRIPTION:{}", escape(&lines.join("\n"))));
        if let Some(u) = e.url.as_deref().filter(|u| u.starts_with("https://")) {
            line(format!("URL:{u}"));
        }
        if e.kind == Some(EventKind::Deadline) {
            line("TRANSP:TRANSPARENT".into());
        }
        line("STATUS:CONFIRMED".into());
        line("END:VEVENT".into());
    }
    line("END:VCALENDAR".into());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_limit_counts_per_client_and_never_grows_past_its_cap() {
        let l = Limiter {
            per_minute: 2,
            seen: Mutex::new(Seen::default()),
        };
        let now = Instant::now();
        let a: IpAddr = "203.0.113.7".parse().unwrap();
        assert!(l.allow(a, now) && l.allow(a, now) && !l.allow(a, now));
        assert!(l.allow(a, now + WINDOW), "a new minute");
        // Addresses in one IPv6 /64 are one client.
        let v6 = |n: u16| IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, n));
        assert!(l.allow(v6(1), now) && l.allow(v6(2), now) && !l.allow(v6(3), now));
        // Full of current addresses: newcomers are refused, known ones not.
        for n in 0..MAX_TRACKED as u32 {
            l.allow(IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + n)), now);
        }
        let len = l.seen.lock().unwrap().by_ip.len();
        assert!(len <= MAX_TRACKED, "{len}");
        assert!(!l.allow("198.51.100.1".parse().unwrap(), now));
        // A minute later the old ones make room.
        assert!(l.allow(
            "198.51.100.1".parse().unwrap(),
            now + WINDOW + Duration::from_secs(2)
        ));
    }

    #[tokio::test]
    async fn silent_connections_are_closed_and_slots_are_bounded() {
        let mut limited = Limited::new(DefaultAcceptor::new());
        limited.slots = Arc::new(Semaphore::new(1));
        limited.lifetime = Duration::from_millis(50);
        let (a, _keep) = tokio::io::duplex(64);
        let (mut stream, ()) = limited.accept(a, ()).await.unwrap();
        // The only slot is taken: the next connection is refused.
        let (b, _keep_b) = tokio::io::duplex(64);
        assert!(limited.accept(b, ()).await.is_err());
        // A client that sends nothing is cut off when its life is up.
        let mut buf = [0u8; 8];
        let err = tokio::io::AsyncReadExt::read(&mut stream, &mut buf)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        drop(stream);
        let (c, _keep_c) = tokio::io::duplex(64);
        assert!(
            limited.accept(c, ()).await.is_ok(),
            "the slot is free again"
        );
    }

    #[test]
    fn ics_escapes_folds_and_keeps_dates() {
        let c = crate::meetings::tests::container("notion", "work", "cal");
        let mut timed = crate::meetings::tests::event(
            &c,
            "a",
            "Tech; sync, weekly",
            "2026-11-23T12:30:00Z",
            "2026-11-23T13:30:00Z",
        );
        timed.location = Some("Room 1\nfloor 2".into());
        let mut day = crate::meetings::tests::event(
            &c,
            "b",
            "Ло",
            "2026-11-25T00:00:00Z",
            "2026-11-26T00:00:00Z",
        );
        day.all_day = true;
        let long = "x".repeat(200);
        let text = render(
            "row-1",
            "Zak",
            &[(timed, vec![long.clone()]), (day, Vec::new())],
            DateTime::parse_from_rfc3339("2026-11-17T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        assert!(text.starts_with("BEGIN:VCALENDAR\r\n"));
        assert!(text.contains("SUMMARY:Tech\\; sync\\, weekly\r\n"));
        assert!(text.contains("LOCATION:Room 1\\nfloor 2\r\n"));
        assert!(text.contains("DTSTART:20261123T123000Z\r\n"));
        assert!(text.contains("DTSTART;VALUE=DATE:20261125\r\nDTEND;VALUE=DATE:20261126\r\n"));
        assert!(
            text.split("\r\n").all(|l| l.len() <= 75),
            "lines are folded"
        );
        let unfolded = text.replace("\r\n ", "");
        assert!(unfolded.contains(&long));
        assert_eq!(text.matches("BEGIN:VEVENT").count(), 2);
        assert!(text.ends_with("END:VCALENDAR\r\n"));
    }
}
