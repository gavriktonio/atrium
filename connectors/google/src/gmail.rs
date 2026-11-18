//! A small, read-only Gmail client signed in as the user ([`UserTokens`]),
//! and the Pub/Sub pull that announces new mail (M8).
//!
//! - `users.watch` makes Gmail publish a note to a Pub/Sub topic whenever
//!   the mailbox changes; it lapses after seven days, so the hub renews it
//!   daily. The note only says "something changed up to history id N".
//! - The hub pulls the subscription (no public endpoint needed), then reads
//!   what changed with `users.history.list` from the history id it stored.
//!   A history id older than about a week answers 404: then the caller
//!   lists recent mail instead.
//!
//! Nothing here changes the mailbox: the scope is `gmail.readonly`.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{Auth, GoogleError, Request, send};
use crate::oauth::UserTokens;

const GMAIL_BASE: &str = "https://gmail.googleapis.com/gmail/v1/";
const PUBSUB_BASE: &str = "https://pubsub.googleapis.com/v1/";
const TIMEOUT: Duration = Duration::from_secs(30);
/// A pull waits for messages on Google's side; give it longer.
const PULL_TIMEOUT: Duration = Duration::from_secs(90);
/// Bodies longer than this are cut (a classifier reads the start).
pub const MAX_BODY: usize = 64 * 1024;
/// Headers kept with a message: who, threading, and what marks bulk mail.
const KEPT_HEADERS: &[&str] = &[
    "from",
    "to",
    "cc",
    "reply-to",
    "subject",
    "date",
    "message-id",
    "in-reply-to",
    "list-id",
    "list-unsubscribe",
    "precedence",
    "auto-submitted",
    "x-auto-response-suppress",
];

/// The mailbox's address and its current history id.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub email_address: String,
    #[serde(deserialize_with = "string_u64")]
    pub history_id: u64,
}

/// A watch Gmail set up: changes from `history_id` on are published until
/// `expiration`.
#[derive(Debug, Clone)]
pub struct Watch {
    pub history_id: u64,
    pub expiration: DateTime<Utc>,
}

/// What changed since a history id.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    /// Ids of messages added with one of the watched labels, oldest first,
    /// each once.
    pub added: Vec<String>,
    /// The mailbox's history id after these changes: the next cursor.
    pub history_id: u64,
}

/// A note from the Pub/Sub subscription.
#[derive(Debug, Clone)]
pub struct Notification {
    pub ack_id: String,
    /// The mailbox it is about.
    pub email_address: Option<String>,
    pub history_id: Option<u64>,
}

fn string_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::String(s) => s.parse().map_err(serde::de::Error::custom),
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| serde::de::Error::custom("not a u64")),
        _ => Err(serde::de::Error::custom("expected a number")),
    }
}

fn as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

pub struct GmailClient {
    http: reqwest::Client,
    tokens: UserTokens,
    gmail: Url,
    pubsub: Url,
    retry_base: Duration,
}

impl GmailClient {
    pub fn new(tokens: UserTokens, http: reqwest::Client) -> Self {
        Self {
            http,
            tokens,
            gmail: Url::parse(GMAIL_BASE).expect("base URL"),
            pubsub: Url::parse(PUBSUB_BASE).expect("base URL"),
            retry_base: Duration::from_millis(500),
        }
    }

    /// Points both APIs at another base URL (tests).
    pub fn with_base(mut self, base: &str) -> Self {
        let base = format!("{}/", base.trim_end_matches('/'));
        self.gmail = Url::parse(&base).expect("base URL");
        self.pubsub = self.gmail.clone();
        self.retry_base = Duration::from_millis(1);
        self
    }

    fn url(base: &Url, segments: &[&str]) -> Url {
        let mut url = base.clone();
        url.path_segments_mut()
            .expect("base URL has a path")
            .pop_if_empty()
            .extend(segments);
        url
    }

    async fn call(
        &self,
        method: Method,
        url: Url,
        query: &[(&str, String)],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, GoogleError> {
        Ok(send(
            &self.http,
            Auth::User(&self.tokens),
            Request {
                method,
                url,
                query,
                body,
                timeout,
                retry_base: self.retry_base,
            },
        )
        .await?
        .unwrap_or_default())
    }

    async fn get(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Value, GoogleError> {
        let url = Self::url(&self.gmail, &[&["users", "me"], segments].concat());
        self.call(Method::GET, url, query, None, TIMEOUT).await
    }

    pub async fn profile(&self) -> Result<Profile, GoogleError> {
        let v = self.get(&["profile"], &[]).await?;
        serde_json::from_value(v).map_err(|e| GoogleError::Network(format!("bad profile: {e}")))
    }

    /// Asks Gmail to publish changes to mail with one of `labels` to
    /// `topic`. Calling it again renews the watch.
    pub async fn watch(&self, topic: &str, labels: &[String]) -> Result<Watch, GoogleError> {
        let url = Self::url(&self.gmail, &["users", "me", "watch"]);
        let body = json!({
            "topicName": topic,
            "labelIds": labels,
            "labelFilterBehavior": "include",
        });
        let v = self
            .call(Method::POST, url, &[], Some(&body), TIMEOUT)
            .await?;
        let history_id = as_u64(&v["historyId"])
            .ok_or_else(|| GoogleError::Network("watch answered no historyId".into()))?;
        let expiration = as_u64(&v["expiration"])
            .and_then(|ms| DateTime::from_timestamp_millis(ms as i64))
            .ok_or_else(|| GoogleError::Network("watch answered no expiration".into()))?;
        Ok(Watch {
            history_id,
            expiration,
        })
    }

    /// Messages added since `start` with one of `labels`. A `start` Gmail
    /// no longer keeps answers [`GoogleError::Api`] with status 404.
    pub async fn changes(&self, start: u64, labels: &[String]) -> Result<Changes, GoogleError> {
        let mut out = Changes {
            added: Vec::new(),
            history_id: start,
        };
        // One label per request is all `history.list` filters on; with
        // several, read everything added and filter here.
        let label = match labels {
            [one] => Some(one.clone()),
            _ => None,
        };
        let mut page: Option<String> = None;
        loop {
            let mut q: Vec<(&str, String)> = vec![
                ("startHistoryId", start.to_string()),
                ("historyTypes", "messageAdded".into()),
                ("maxResults", "500".into()),
            ];
            if let Some(l) = &label {
                q.push(("labelId", l.clone()));
            }
            if let Some(p) = &page {
                q.push(("pageToken", p.clone()));
            }
            let v = self.get(&["history"], &q).await?;
            for h in v["history"].as_array().into_iter().flatten() {
                for added in h["messagesAdded"].as_array().into_iter().flatten() {
                    let m = &added["message"];
                    let Some(id) = m["id"].as_str() else { continue };
                    let has_label = m["labelIds"]
                        .as_array()
                        .is_some_and(|ls| ls.iter().any(|l| labels.iter().any(|w| l == w)));
                    if (label.is_some() || has_label) && !out.added.iter().any(|a| a == id) {
                        out.added.push(id.to_owned());
                    }
                }
            }
            if let Some(h) = as_u64(&v["historyId"]) {
                out.history_id = out.history_id.max(h);
            }
            match v["nextPageToken"].as_str() {
                Some(p) => page = Some(p.to_owned()),
                None => return Ok(out),
            }
        }
    }

    /// Ids of messages matching a Gmail search (`in:inbox newer_than:2d`),
    /// oldest first.
    pub async fn search(&self, q: &str) -> Result<Vec<String>, GoogleError> {
        let mut ids = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut query: Vec<(&str, String)> =
                vec![("q", q.to_owned()), ("maxResults", "500".into())];
            if let Some(p) = &page {
                query.push(("pageToken", p.clone()));
            }
            let v = self.get(&["messages"], &query).await?;
            ids.extend(
                v["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m["id"].as_str().map(str::to_owned)),
            );
            match v["nextPageToken"].as_str() {
                Some(p) => page = Some(p.to_owned()),
                None => break,
            }
        }
        // Gmail lists newest first.
        ids.reverse();
        Ok(ids)
    }

    /// One message, whole; None once it is gone (deleted since).
    pub async fn message(&self, id: &str) -> Result<Option<Value>, GoogleError> {
        match self
            .get(&["messages", id], &[("format", "full".into())])
            .await
        {
            Ok(v) => Ok(Some(v)),
            Err(e) if matches!(e.status(), Some(404)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Waits for notes on `subscription` (`projects/p/subscriptions/s`);
    /// answers none when nothing came in time.
    pub async fn pull(&self, subscription: &str) -> Result<Vec<Notification>, GoogleError> {
        let url = self.subscription_url(subscription, "pull")?;
        let body = json!({ "maxMessages": 100 });
        let v = match self
            .call(Method::POST, url, &[], Some(&body), PULL_TIMEOUT)
            .await
        {
            Ok(v) => v,
            // A long pull that ran out of time is an empty answer.
            Err(GoogleError::Network(m)) if m.contains("timed out") => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(v["receivedMessages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let ack_id = r["ackId"].as_str()?.to_owned();
                let note = r["message"]["data"]
                    .as_str()
                    .and_then(|d| STANDARD.decode(d).ok())
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .unwrap_or_default();
                Some(Notification {
                    ack_id,
                    email_address: note["emailAddress"].as_str().map(str::to_owned),
                    history_id: as_u64(&note["historyId"]),
                })
            })
            .collect())
    }

    /// Tells Pub/Sub these notes were handled, so they are not sent again.
    pub async fn acknowledge(
        &self,
        subscription: &str,
        ack_ids: &[String],
    ) -> Result<(), GoogleError> {
        if ack_ids.is_empty() {
            return Ok(());
        }
        let url = self.subscription_url(subscription, "acknowledge")?;
        self.call(
            Method::POST,
            url,
            &[],
            Some(&json!({ "ackIds": ack_ids })),
            TIMEOUT,
        )
        .await?;
        Ok(())
    }

    fn subscription_url(&self, subscription: &str, verb: &str) -> Result<Url, GoogleError> {
        let parts: Vec<&str> = subscription.split('/').collect();
        let [p, project, s, name] = parts.as_slice() else {
            return Err(GoogleError::Auth(format!(
                "subscription {subscription:?} is not projects/<project>/subscriptions/<name>"
            )));
        };
        if *p != "projects" || *s != "subscriptions" {
            return Err(GoogleError::Auth(format!(
                "subscription {subscription:?} is not projects/<project>/subscriptions/<name>"
            )));
        }
        Ok(Self::url(
            &self.pubsub,
            &[
                "projects",
                project,
                "subscriptions",
                &format!("{name}:{verb}"),
            ],
        ))
    }
}

/// A name and an address, from a header like `Ada <ada@example.org>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

/// A Gmail message read into fields.
#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    pub thread_id: String,
    pub history_id: Option<u64>,
    pub labels: Vec<String>,
    /// When Gmail received it.
    pub received_at: DateTime<Utc>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    /// Gmail's short excerpt.
    pub snippet: String,
    /// The plain-text body (from the HTML when there is no text part), cut
    /// at [`MAX_BODY`].
    pub body: String,
    /// The headers in [`KEPT_HEADERS`], names lowercased.
    pub headers: BTreeMap<String, String>,
    /// Names of attached files.
    pub attachments: Vec<String>,
}

impl Message {
    /// Reads a `format=full` message.
    pub fn parse(v: &Value) -> Option<Self> {
        let id = v["id"].as_str()?.to_owned();
        let payload = &v["payload"];
        let mut headers = BTreeMap::new();
        for h in payload["headers"].as_array().into_iter().flatten() {
            let (Some(n), Some(val)) = (h["name"].as_str(), h["value"].as_str()) else {
                continue;
            };
            let n = n.to_ascii_lowercase();
            if KEPT_HEADERS.contains(&n.as_str()) {
                headers.entry(n).or_insert_with(|| val.to_owned());
            }
        }
        let received_at = as_u64(&v["internalDate"])
            .and_then(|ms| DateTime::from_timestamp_millis(ms as i64))
            .unwrap_or(DateTime::UNIX_EPOCH);
        let mut text = None;
        let mut html = None;
        let mut attachments = Vec::new();
        walk(payload, &mut text, &mut html, &mut attachments);
        let mut body = text
            .or_else(|| html.map(|h| html_to_text(&h)))
            .unwrap_or_default();
        cut(&mut body, MAX_BODY);
        Some(Self {
            id,
            thread_id: v["threadId"].as_str().unwrap_or_default().to_owned(),
            history_id: as_u64(&v["historyId"]),
            labels: v["labelIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_owned))
                .collect(),
            received_at,
            from: headers
                .get("from")
                .and_then(|f| addresses(f).into_iter().next()),
            to: headers.get("to").map(|t| addresses(t)).unwrap_or_default(),
            cc: headers.get("cc").map(|t| addresses(t)).unwrap_or_default(),
            subject: headers.get("subject").cloned().unwrap_or_default(),
            snippet: html_entities(v["snippet"].as_str().unwrap_or_default()),
            body,
            headers,
            attachments,
        })
    }
}

/// Collects the first text/plain and text/html bodies and the attachments'
/// names, depth first.
fn walk(
    part: &Value,
    text: &mut Option<String>,
    html: &mut Option<String>,
    files: &mut Vec<String>,
) {
    let mime = part["mimeType"].as_str().unwrap_or_default();
    if let Some(name) = part["filename"].as_str().filter(|n| !n.is_empty()) {
        files.push(name.to_owned());
        return;
    }
    if let Some(data) = part["body"]["data"].as_str() {
        let decoded = decode(data);
        match mime {
            "text/plain" if text.is_none() => *text = decoded,
            "text/html" if html.is_none() => *html = decoded,
            _ => {}
        }
    }
    for p in part["parts"].as_array().into_iter().flatten() {
        walk(p, text, html, files);
    }
}

fn decode(data: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(data.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(data))
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
}

fn cut(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

/// Splits an address header (`"Doe, Jane" <j@x.org>, bob@y.org`).
pub fn addresses(header: &str) -> Vec<Address> {
    let mut out = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut angle) = (false, false);
    for c in header.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                out.extend(address(&current));
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    out.extend(address(&current));
    out
}

fn address(s: &str) -> Option<Address> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (name, email) = match (s.rfind('<'), s.rfind('>')) {
        (Some(a), Some(b)) if a < b => (s[..a].trim(), s[a + 1..b].trim()),
        _ => ("", s),
    };
    let name = name.trim_matches('"').trim();
    Some(Address {
        name: (!name.is_empty()).then(|| name.to_owned()),
        email: email.to_ascii_lowercase(),
    })
}

/// Plain text from an HTML body: no scripts, styles or tags; blocks on
/// their own lines; common entities decoded.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        if html[i..].starts_with('<') {
            // An unclosed tag runs to the end; byte offsets stay on char
            // boundaries because `<` and `>` are ASCII.
            let close = html[i..].find('>').map(|e| i + e);
            let end = close.map_or(html.len(), |c| c + 1);
            let tag = lower[i + 1..close.unwrap_or(html.len())]
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
                .next()
                .unwrap_or_default()
                .to_owned();
            if (tag == "script" || tag == "style") && !lower[i + 1..].starts_with('/') {
                let close = format!("</{tag}");
                i = lower[end..].find(&close).map_or(html.len(), |c| end + c);
                continue;
            }
            if matches!(
                tag.as_str(),
                "br" | "p"
                    | "div"
                    | "tr"
                    | "li"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "table"
                    | "blockquote"
            ) {
                out.push('\n');
            }
            i = end;
        } else {
            let next = html[i..].find('<').map_or(html.len(), |n| i + n);
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let text = html_entities(&out);
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() && lines.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_owned()
}

fn html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(a) = rest.find('&') {
        out.push_str(&rest[..a]);
        rest = &rest[a..];
        // Bytes, not a `str` slice: the tenth byte may fall inside a
        // character (`&#39;Привет`). `;` is ASCII, so `semi` is a boundary.
        let Some(semi) = rest.bytes().take(10).position(|b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..semi];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                .ok()
                .and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::OAuthClient;
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn client(server: &MockServer) -> GmailClient {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": "t"})))
            .mount(server)
            .await;
        let oauth = OAuthClient::new("id", "s").with_token_uri(&format!("{}/token", server.uri()));
        GmailClient::new(
            UserTokens::new(oauth, "r", reqwest::Client::new()),
            reqwest::Client::new(),
        )
        .with_base(&server.uri())
    }

    fn b64(s: &str) -> String {
        URL_SAFE_NO_PAD.encode(s)
    }

    #[test]
    fn parses_a_multipart_message() {
        let v = json!({
            "id": "m1", "threadId": "t1", "historyId": "77", "internalDate": "1763100000000",
            "labelIds": ["INBOX", "UNREAD"], "snippet": "Can you send the &quot;draft&quot;",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    {"name": "From", "value": "\"Doe, Jane\" <Jane@Example.org>"},
                    {"name": "To", "value": "me@example.com, Bob <bob@example.com>"},
                    {"name": "Subject", "value": "Draft for Friday"},
                    {"name": "List-Unsubscribe", "value": "<mailto:u@x>"},
                    {"name": "X-Ignored", "value": "no"}
                ],
                "parts": [
                    {"mimeType": "multipart/alternative", "parts": [
                        {"mimeType": "text/plain", "body": {"data": b64("Hi,\r\ncan you send the draft by Friday?")}},
                        {"mimeType": "text/html", "body": {"data": b64("<p>Hi</p>")}}
                    ]},
                    {"mimeType": "application/pdf", "filename": "plan.pdf", "body": {"attachmentId": "a"}}
                ]
            }
        });
        let m = Message::parse(&v).unwrap();
        assert_eq!(m.thread_id, "t1");
        assert_eq!(m.history_id, Some(77));
        assert_eq!(m.received_at.timestamp(), 1_763_100_000);
        assert_eq!(
            m.from,
            Some(Address {
                name: Some("Doe, Jane".into()),
                email: "jane@example.org".into()
            })
        );
        assert_eq!(m.to.len(), 2);
        assert_eq!(m.to[1].name.as_deref(), Some("Bob"));
        assert_eq!(m.subject, "Draft for Friday");
        assert_eq!(m.body, "Hi,\ncan you send the draft by Friday?");
        assert_eq!(m.snippet, "Can you send the \"draft\"");
        assert_eq!(m.attachments, ["plan.pdf"]);
        assert!(m.headers.contains_key("list-unsubscribe"));
        assert!(!m.headers.contains_key("x-ignored"));
    }

    #[test]
    fn html_only_mail_becomes_text() {
        let html = "<html><head><style>p{color:red}</style></head><body><p>Hello&nbsp;there</p>\
                    <script>alert(1)</script><div>Line&nbsp;2 &amp; more &#8212; end</div><br>x</body></html>";
        assert_eq!(
            html_to_text(html),
            "Hello there\n\nLine 2 & more \u{2014} end\n\nx"
        );
        let v =
            json!({"id": "m", "payload": {"mimeType": "text/html", "body": {"data": b64(html)}}});
        assert!(Message::parse(&v).unwrap().body.starts_with("Hello there"));
    }

    #[test]
    fn text_outside_ascii_never_splits_a_character() {
        // The tenth byte after `&` falls inside `и`.
        assert_eq!(html_entities("&#39;Привет, &amp; всё"), "'Привет, & всё");
        assert_eq!(html_entities("&abcdefgh€"), "&abcdefgh€");
        // An unclosed tag that ends in a multi-byte character.
        assert_eq!(html_to_text("Привет <a href=é"), "Привет");
        assert_eq!(html_to_text("<é"), "");
        let v = json!({"id": "m", "snippet": "&#39;Привет", "payload": {}});
        assert_eq!(Message::parse(&v).unwrap().snippet, "'Привет");
    }

    #[test]
    fn long_bodies_are_cut_on_a_character() {
        let mut s = "é".repeat(MAX_BODY);
        cut(&mut s, MAX_BODY);
        assert!(s.len() <= MAX_BODY && s.chars().all(|c| c == 'é'));
    }

    #[tokio::test]
    async fn reads_changes_across_pages() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .and(query_param("startHistoryId", "100"))
            .and(query_param("labelId", "INBOX"))
            .and(query_param("pageToken", "p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "history": [{"messagesAdded": [{"message": {"id": "b", "labelIds": ["INBOX"]}}]}],
                "historyId": "130"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .and(query_param("startHistoryId", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "history": [
                    {"messagesAdded": [{"message": {"id": "a", "labelIds": ["INBOX"]}}]},
                    {"messagesAdded": [{"message": {"id": "a", "labelIds": ["INBOX"]}}]}
                ],
                "historyId": "120", "nextPageToken": "p2"
            })))
            .mount(&server)
            .await;
        let ch = c.changes(100, &["INBOX".into()]).await.unwrap();
        assert_eq!(ch.added, ["a", "b"]);
        assert_eq!(ch.history_id, 130);
    }

    #[tokio::test]
    async fn an_old_cursor_answers_404() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .respond_with(ResponseTemplate::new(404).set_body_json(
                json!({"error": {"code": 404, "message": "Requested entity was not found."}}),
            ))
            .mount(&server)
            .await;
        let err = c.changes(1, &["INBOX".into()]).await.unwrap_err();
        assert_eq!(err.status(), Some(404));
    }

    #[tokio::test]
    async fn watches_pulls_and_acknowledges() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("POST"))
            .and(path("/users/me/watch"))
            .and(body_json(json!({"topicName": "projects/p/topics/t", "labelIds": ["INBOX"], "labelFilterBehavior": "include"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"historyId": "500", "expiration": "1763700000000"}),
            ))
            .mount(&server)
            .await;
        let w = c
            .watch("projects/p/topics/t", &["INBOX".into()])
            .await
            .unwrap();
        assert_eq!(w.history_id, 500);
        assert_eq!(w.expiration.timestamp(), 1_763_700_000);

        let note = STANDARD.encode(r#"{"emailAddress":"me@example.com","historyId":501}"#);
        Mock::given(method("POST"))
            .and(path("/projects/p/subscriptions/s:pull"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "receivedMessages": [{"ackId": "k1", "message": {"data": note, "messageId": "1"}}]
            })))
            .mount(&server)
            .await;
        let notes = c.pull("projects/p/subscriptions/s").await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].email_address.as_deref(), Some("me@example.com"));
        assert_eq!(notes[0].history_id, Some(501));

        Mock::given(method("POST"))
            .and(path("/projects/p/subscriptions/s:acknowledge"))
            .and(body_json(json!({"ackIds": ["k1"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        c.acknowledge("projects/p/subscriptions/s", &["k1".into()])
            .await
            .unwrap();
        assert!(c.pull("bad").await.is_err());
    }

    #[tokio::test]
    async fn search_lists_oldest_first_and_gone_messages_are_none() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("GET"))
            .and(path("/users/me/messages"))
            .and(query_param("q", "in:inbox newer_than:2d"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"messages": [{"id": "new"}, {"id": "old"}]})),
            )
            .mount(&server)
            .await;
        assert_eq!(
            c.search("in:inbox newer_than:2d").await.unwrap(),
            ["old", "new"]
        );
        Mock::given(method("GET"))
            .and(path("/users/me/messages/gone"))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "nf"}})),
            )
            .mount(&server)
            .await;
        assert!(c.message("gone").await.unwrap().is_none());
    }
}
