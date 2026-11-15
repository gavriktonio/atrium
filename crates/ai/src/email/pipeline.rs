//! The four steps for one email (ADR 0033): rules, the scorer, triage
//! when the scorer isn't sure, extraction for actionable mail. Every
//! model call goes to the Mac's Ollama and is local only: when it can't
//! be reached the answer is [`Error::Unavailable`] and the caller waits.

use std::sync::Arc;

use atrium_core::model::{Priority, TaskStatus};
use atrium_core::{Error, Result};
use chrono::{Datelike, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::head::{ACT_ABOVE, Head, SKIP_BELOW};
use super::{Context, DecidedBy, Decision, Email, Item, ItemKind, Leaf, Lesson, lessons, rules};
use crate::embed::OllamaEmbedder;
use crate::prompts::{self, EMAIL_EXTRACT_V2 as EXTRACT, EMAIL_TRIAGE_V2 as TRIAGE};
use crate::providers::OllamaProvider;
use crate::router::Router;
use crate::{Embedder, JsonRequest, LlmProvider, Privacy, dates};

pub const DEFAULT_TRIAGE_MODEL: &str = "qwen3.5:4b-mxfp8";
pub const DEFAULT_EXTRACT_MODEL: &str = "qwen3.8:27b-dflash2-nvfp4";
pub const DEFAULT_EMBED_MODEL: &str = "qwen3-embedding:0.6b";
/// Small models are let go soon, so the Nemotron adapter isn't blocked.
const SMALL_KEEP_ALIVE: &str = "60s";
/// The extractor stays for a batch.
const EXTRACT_KEEP_ALIVE: &str = "10m";
/// Body characters the models read.
const TRIAGE_BODY: usize = 2_500;
const EXTRACT_BODY: usize = 8_000;
const MAX_ITEMS: usize = 5;
const MAX_TITLE: usize = 120;

/// The models on the Mac.
#[derive(Clone)]
pub struct Models {
    pub embedder: Arc<OllamaEmbedder>,
    pub triage: Arc<OllamaProvider>,
    pub extract: Arc<OllamaProvider>,
}

impl Models {
    /// The three models at `ollama_url`; None takes the defaults.
    pub fn new(
        ollama_url: &str,
        triage: Option<&str>,
        extract: Option<&str>,
        embed: Option<&str>,
    ) -> Self {
        let embed = embed.unwrap_or(DEFAULT_EMBED_MODEL);
        Self {
            embedder: Arc::new(
                OllamaEmbedder::new(
                    "email-embedder",
                    ollama_url,
                    embed,
                    &crate::embed::space_id(embed, crate::embed::DEFAULT_DIMENSIONS),
                    crate::embed::DEFAULT_DIMENSIONS,
                )
                .with_keep_alive(SMALL_KEEP_ALIVE),
            ),
            triage: Arc::new(
                OllamaProvider::new(ollama_url, triage.unwrap_or(DEFAULT_TRIAGE_MODEL))
                    .with_keep_alive(SMALL_KEEP_ALIVE),
            ),
            extract: Arc::new(
                OllamaProvider::new(ollama_url, extract.unwrap_or(DEFAULT_EXTRACT_MODEL))
                    .with_keep_alive(EXTRACT_KEEP_ALIVE),
            ),
        }
    }
}

/// Runs the pipeline; `head` is the mailbox's scorer, when it has one.
#[derive(Clone)]
pub struct Classifier {
    models: Models,
}

#[derive(Deserialize)]
struct TriageAnswer {
    label: String,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct ExtractAnswer {
    #[serde(default)]
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    kind: ItemKind,
    title: String,
    project: Option<String>,
    assignee: Option<String>,
    priority: Option<Priority>,
    due: Option<String>,
    task: Option<String>,
    status: Option<String>,
    start: Option<String>,
    minutes: Option<u32>,
    quote: Option<String>,
    #[serde(default)]
    reason: String,
}

fn or_dash(s: &str) -> &str {
    if s.trim().is_empty() { "-" } else { s }
}

fn addresses(list: &[super::Address]) -> String {
    list.iter()
        .map(super::Address::display)
        .collect::<Vec<_>>()
        .join(", ")
}

fn body(e: &Email, n: usize) -> String {
    let mut b: String = e.body.chars().take(n).collect();
    if e.body.chars().count() > n {
        b.push_str("\n[…]");
    }
    b
}

/// Mailbox signals the triage model may weigh.
fn signals(e: &Email) -> String {
    let mut s: Vec<String> = Vec::new();
    for h in ["list-id", "list-unsubscribe", "precedence", "reply-to"] {
        if let Some(v) = e.headers.get(h) {
            s.push(format!("{h}: {}", v.chars().take(120).collect::<String>()));
        }
    }
    let cats: Vec<&str> = e
        .labels
        .iter()
        .filter(|l| l.starts_with("CATEGORY_") || l.as_str() == "IMPORTANT")
        .map(String::as_str)
        .collect();
    if !cats.is_empty() {
        s.push(format!("Gmail labels: {}", cats.join(", ")));
    }
    if let Some(c) = e.apple.as_ref().and_then(|a| a.category) {
        let name = ["Primary", "Transactions", "Updates", "Promotions"]
            .get(c as usize)
            .copied()
            .unwrap_or("?");
        s.push(format!("Apple Mail category: {name}"));
    }
    if s.is_empty() {
        "-".into()
    } else {
        s.join("; ")
    }
}

fn me(ctx: &Context) -> (String, String) {
    (
        ctx.me
            .as_ref()
            .map_or("the user".into(), |m| m.name.clone()),
        or_dash(&ctx.addresses.join(", ")).to_owned(),
    )
}

/// The prompt section with the lessons for `e`.
fn feedback(e: &Email, ctx: &Context, embedding: Option<&[f32]>) -> String {
    lessons::section(&Lesson::pick(&ctx.lessons, e, embedding))
}

pub(crate) fn triage_request(e: &Email, ctx: &Context, embedding: Option<&[f32]>) -> JsonRequest {
    let (me, addrs) = me(ctx);
    let feedback = feedback(e, ctx, embedding);
    let received = e.received_at.map(|t| t.to_rfc3339()).unwrap_or_default();
    let from = e
        .from
        .as_ref()
        .map(super::Address::display)
        .unwrap_or_default();
    let vars = [
        ("me", me.as_str()),
        ("addresses", addrs.as_str()),
        ("from", or_dash(&from)),
        ("to", &addresses(&e.to)),
        ("cc", &addresses(&e.cc)),
        ("subject", or_dash(&e.subject)),
        ("received", or_dash(&received)),
        ("signals", &signals(e)),
        ("body", &body(e, TRIAGE_BODY)),
        ("feedback", &feedback),
    ];
    let labels: Vec<&str> = Leaf::ALL.iter().map(|l| l.as_str()).collect();
    let schema = json!({
        "type": "object",
        "properties": {
            "label": {"type": "string", "enum": labels},
            "reason": {"type": "string"},
        },
        "required": ["label", "reason"],
        "additionalProperties": false,
    });
    let mut req = JsonRequest::new(
        TRIAGE.id,
        prompts::render(TRIAGE.system, &[]),
        prompts::render(TRIAGE.user, &vars),
        schema,
    );
    req.privacy = Privacy::LocalOnly;
    req
}

pub(crate) fn extract_request(e: &Email, ctx: &Context, embedding: Option<&[f32]>) -> JsonRequest {
    let (me, addrs) = me(ctx);
    let feedback = feedback(e, ctx, embedding);
    let tz = ctx.tz();
    let now = ctx.now.or(e.received_at).unwrap_or_else(Utc::now);
    let today = dates::local_today(now, tz);
    let projects = ctx
        .projects
        .iter()
        .map(|p| {
            format!(
                "- {}: {}; aliases: {}; keywords: {}; people: {}",
                p.id,
                p.name,
                or_dash(&p.aliases.join(", ")),
                or_dash(&p.keywords.join(", ")),
                or_dash(&p.people.join(", "))
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let people = ctx
        .people
        .iter()
        .map(|p| format!("- {}: {}", p.id, p.name))
        .collect::<Vec<_>>()
        .join("\n");
    let tasks = Context::pick_tasks(&ctx.tasks, e, 15)
        .iter()
        .map(|t| {
            format!(
                "- {}: {}; {}; due {}; {}",
                t.key,
                t.title,
                t.project.as_deref().unwrap_or("-"),
                t.due.map_or("-".into(), |d| d.to_string()),
                t.status.as_deref().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let received = e.received_at.map(|t| t.to_rfc3339()).unwrap_or_default();
    let from = e
        .from
        .as_ref()
        .map(super::Address::display)
        .unwrap_or_default();
    let today_s = today.to_string();
    let weekday = today.weekday().to_string();
    let tz_s = tz.to_string();
    let vars = [
        ("today", today_s.as_str()),
        ("weekday", weekday.as_str()),
        ("timezone", tz_s.as_str()),
        ("me", me.as_str()),
        ("addresses", addrs.as_str()),
        ("projects", or_dash(&projects)),
        ("people", or_dash(&people)),
        ("tasks", or_dash(&tasks)),
        ("from", or_dash(&from)),
        ("to", &addresses(&e.to)),
        ("cc", &addresses(&e.cc)),
        ("subject", or_dash(&e.subject)),
        ("received", or_dash(&received)),
        ("body", &body(e, EXTRACT_BODY)),
        ("feedback", &feedback),
    ];
    let nullable_enum = |values: Vec<String>| -> Value {
        if values.is_empty() {
            json!({"type": "null"})
        } else {
            let mut v: Vec<Value> = values.into_iter().map(Value::String).collect();
            v.push(Value::Null);
            json!({"enum": v})
        }
    };
    let schema = json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "maxItems": MAX_ITEMS,
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["task", "reply", "meeting", "task_change"]},
                        "title": {"type": "string"},
                        "project": nullable_enum(ctx.projects.iter().map(|p| p.id.clone()).collect()),
                        "assignee": nullable_enum(ctx.people.iter().map(|p| p.id.clone()).collect()),
                        "priority": {"enum": ["urgent", "high", "medium", "low", null]},
                        "due": {"type": ["string", "null"]},
                        "task": {"type": ["string", "null"]},
                        "status": {"enum": ["done", "cancelled", "in_progress", null]},
                        "start": {"type": ["string", "null"]},
                        "minutes": {"type": ["integer", "null"]},
                        "quote": {"type": ["string", "null"]},
                        "reason": {"type": "string"},
                    },
                    "required": ["kind", "title", "project", "assignee", "priority", "due",
                                 "task", "status", "start", "minutes", "quote", "reason"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["items"],
        "additionalProperties": false,
    });
    let mut req = JsonRequest::new(
        EXTRACT.id,
        prompts::render(EXTRACT.system, &[]),
        prompts::render(EXTRACT.user, &vars),
        schema,
    );
    req.privacy = Privacy::LocalOnly;
    req
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

/// Turns the extractor's answer into items: ids checked, the deadline and
/// the meeting time resolved in the recipient's time zone.
pub(crate) fn interpret_items(answer: &Value, e: &Email, ctx: &Context) -> Result<Vec<Item>> {
    let parsed: ExtractAnswer = serde_json::from_value(answer.clone())
        .map_err(|err| Error::connector("email", format!("bad extraction: {err}")))?;
    let tz = ctx.tz();
    let now = ctx.now.or(e.received_at).unwrap_or_else(Utc::now);
    let today = dates::local_today(now, tz);
    let known_task = |k: &str| ctx.tasks.iter().any(|t| t.key.eq_ignore_ascii_case(k));
    let mut out = Vec::new();
    for raw in parsed.items.into_iter().take(MAX_ITEMS) {
        let title = clip(&raw.title, MAX_TITLE);
        if title.is_empty() {
            continue;
        }
        let task = raw.task.filter(|t| known_task(t));
        let kind = match (raw.kind, &task) {
            (ItemKind::TaskChange, None) => ItemKind::Task,
            (k, _) => k,
        };
        let due_phrase = raw.due.map(|d| clip(&d, 80)).filter(|d| !d.is_empty());
        let start = raw
            .start
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%dT%H:%M").ok())
            .and_then(|t| tz.from_local_datetime(&t).earliest())
            .map(|t| t.fixed_offset());
        out.push(Item {
            kind,
            title,
            project: raw
                .project
                .filter(|p| ctx.projects.iter().any(|x| &x.id == p)),
            assignee: raw
                .assignee
                .filter(|a| ctx.people.iter().any(|x| &x.id == a)),
            priority: raw.priority,
            due: due_phrase.as_deref().and_then(|d| dates::resolve(d, today)),
            due_phrase,
            task: if kind == ItemKind::TaskChange {
                task
            } else {
                None
            },
            status: match raw.status.as_deref() {
                Some("done") if kind == ItemKind::TaskChange => Some(TaskStatus::Done),
                Some("cancelled") if kind == ItemKind::TaskChange => Some(TaskStatus::Cancelled),
                Some("in_progress") if kind == ItemKind::TaskChange => Some(TaskStatus::InProgress),
                _ => None,
            },
            start: if kind == ItemKind::Meeting {
                start
            } else {
                None
            },
            minutes: raw.minutes.filter(|m| (5..=600).contains(m)),
            quote: raw.quote.map(|q| clip(&q, 300)).filter(|q| !q.is_empty()),
            reason: clip(&raw.reason, 160),
        });
    }
    Ok(out)
}

impl Classifier {
    pub fn new(models: Models) -> Self {
        Self { models }
    }

    pub fn models(&self) -> &Models {
        &self.models
    }

    /// Whether the Mac's Ollama answers (with the extractor available).
    pub async fn available(&self) -> bool {
        self.models.extract.available().await
    }

    async fn ask(&self, provider: &Arc<OllamaProvider>, req: &JsonRequest) -> Result<Value> {
        let router = Router::new(vec![provider.clone() as Arc<dyn LlmProvider>]);
        Ok(router.complete_json(req).await?.value)
    }

    /// The triage model: the extractor itself when it is loaded already.
    async fn triage_model(&self) -> &Arc<OllamaProvider> {
        let loaded = self.models.extract.loaded().await;
        if loaded.iter().any(|m| m == self.models.extract.model()) {
            &self.models.extract
        } else {
            &self.models.triage
        }
    }

    /// What can be decided while the Mac is known to be away: bulk mail by
    /// a rule; anything else is [`Error::Unavailable`].
    pub fn classify_offline(e: &Email) -> Result<Decision> {
        rules::prefilter(e)
            .map(|(leaf, reason)| Decision::skip(leaf, reason, DecidedBy::Rule))
            .ok_or_else(|| Error::Unavailable("waiting for the Mac".into()))
    }

    /// Classifies one email. `head` is the mailbox's scorer, if it has a
    /// trusted one.
    pub async fn classify(
        &self,
        e: &Email,
        ctx: &Context,
        head: Option<&Head>,
    ) -> Result<Decision> {
        let embedding = match self.models.embedder.embed(&[e.embedding_text()]).await {
            Ok(mut v) => v.pop(),
            Err(err) => {
                // Bulk mail is decided without the Mac; the rest waits.
                if let Some((leaf, reason)) = rules::prefilter(e) {
                    return Ok(Decision::skip(leaf, reason, DecidedBy::Rule));
                }
                return Err(Error::Unavailable(format!("email embedder: {err}")));
            }
        };
        let mut d = self.decide(e, ctx, head, embedding.as_deref()).await?;
        d.embedding = embedding;
        Ok(d)
    }

    async fn decide(
        &self,
        e: &Email,
        ctx: &Context,
        head: Option<&Head>,
        embedding: Option<&[f32]>,
    ) -> Result<Decision> {
        if let Some((leaf, reason)) = rules::prefilter(e) {
            return Ok(Decision::skip(leaf, reason, DecidedBy::Rule));
        }
        let score = head
            .filter(|h| h.trusted())
            .zip(embedding)
            .and_then(|(h, x)| h.score(x));
        let p = score.as_ref().map(|s| s.p_actionable());
        let mut models = Vec::new();
        let (leaf, reason) = match &score {
            Some(s) if s.p_actionable() < SKIP_BELOW => {
                let mut d =
                    Decision::skip(s.best(false), "the scorer is confident", DecidedBy::Scorer);
                d.p_actionable = p;
                return Ok(d);
            }
            Some(s) if s.p_actionable() > ACT_ABOVE => (s.best(true), String::new()),
            _ => {
                let model = self.triage_model().await;
                models.push(model.model().to_owned());
                let v = self.ask(model, &triage_request(e, ctx, embedding)).await?;
                let t: TriageAnswer = serde_json::from_value(v)
                    .map_err(|err| Error::connector("email", format!("bad triage: {err}")))?;
                let leaf = Leaf::parse(&t.label).ok_or_else(|| {
                    Error::connector("email", format!("unknown label {}", t.label))
                })?;
                if !leaf.actionable() {
                    let mut d = Decision::skip(leaf, clip(&t.reason, 160), DecidedBy::Triage);
                    d.p_actionable = p;
                    d.models = models;
                    return Ok(d);
                }
                (leaf, clip(&t.reason, 160))
            }
        };
        models.push(self.models.extract.model().to_owned());
        let v = self
            .ask(&self.models.extract, &extract_request(e, ctx, embedding))
            .await?;
        let items = interpret_items(&v, e, ctx)?;
        if items.is_empty() {
            let mut d = Decision::skip(Leaf::Fyi, "nothing is asked of you", DecidedBy::Extractor);
            d.p_actionable = p;
            d.models = models;
            return Ok(d);
        }
        let leaf = items.first().map_or(leaf, |i| i.kind.leaf());
        let reason = if reason.is_empty() {
            items[0].reason.clone()
        } else {
            reason
        };
        Ok(Decision {
            actionable: true,
            leaf,
            reason,
            by: DecidedBy::Extractor,
            items,
            p_actionable: p,
            models,
            embedding: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::{Address, PersonHint, ProjectHint, TaskHint};

    fn email() -> Email {
        Email {
            mailbox: "personal".into(),
            message_id: "m1".into(),
            from: Some(Address {
                name: Some("Ada Lovelace".into()),
                email: "ada@example.org".into(),
            }),
            to: vec![Address {
                name: None,
                email: "me@example.com".into(),
            }],
            subject: "Launch plan".into(),
            body: "Can you send the launch plan by Thursday? And let's find time for a sync."
                .into(),
            received_at: Some("2026-11-16T09:00:00Z".parse().unwrap()),
            ..Default::default()
        }
    }

    fn ctx() -> Context {
        Context {
            me: Some(PersonHint {
                id: "anton".into(),
                name: "Anton".into(),
                emails: vec![],
            }),
            addresses: vec!["me@example.com".into()],
            projects: vec![ProjectHint {
                id: "launch".into(),
                name: "Launch".into(),
                ..Default::default()
            }],
            people: vec![PersonHint {
                id: "anton".into(),
                name: "Anton".into(),
                emails: vec![],
            }],
            tasks: vec![TaskHint {
                key: "LAU-7".into(),
                title: "Write the launch plan".into(),
                ..Default::default()
            }],
            timezone: Some(chrono_tz::Europe::Amsterdam),
            now: None,
            lessons: vec![],
        }
    }

    #[test]
    fn requests_carry_the_email_and_its_context() {
        let t = triage_request(&email(), &ctx(), None);
        assert_eq!(t.template, "email_triage/v2");
        assert_eq!(t.privacy, Privacy::LocalOnly);
        assert!(t.user.contains("Ada Lovelace <ada@example.org>"));
        assert!(!t.user.contains("{{"), "{}", t.user);
        assert!(
            !t.user.contains("said about similar"),
            "no lessons, no section"
        );
        let x = extract_request(&email(), &ctx(), None);
        assert!(x.user.contains("2026-11-16 (Mon)"), "{}", x.user);
        assert!(x.user.contains("- launch: Launch"));
        assert!(x.user.contains("- LAU-7: Write the launch plan"));
        assert!(!x.user.contains("{{"), "{}", x.user);
        assert_eq!(
            x.schema["properties"]["items"]["items"]["properties"]["project"]["enum"],
            json!(["launch", null])
        );
    }

    #[test]
    fn lessons_from_the_same_sender_reach_both_prompts() {
        let mut c = ctx();
        c.lessons = vec![Lesson {
            key: "email:personal:old".into(),
            from: Some("Ada Lovelace <ada@example.org>".into()),
            subject: Some("Weekly update".into()),
            proposed: vec!["Reply to Ada".into()],
            reason: Some(atrium_core::inbox::FeedbackReason::NotForMe),
            comment: Some("Ada's weekly updates never need me".into()),
            embedding: None,
        }];
        for user in [
            triage_request(&email(), &c, None).user,
            extract_request(&email(), &c, None).user,
        ] {
            assert!(
                user.contains("What the user said about similar emails"),
                "{user}"
            );
            assert!(
                user.contains("\"Ada's weekly updates never need me\""),
                "{user}"
            );
        }
    }

    #[test]
    fn interprets_items_and_resolves_dates() {
        let answer = json!({"items": [
            {"kind": "task", "title": "Send the launch plan to Ada", "project": "launch",
             "assignee": "anton", "priority": "medium", "due": "by Thursday", "task": null,
             "status": null, "start": null, "minutes": null,
             "quote": "Can you send the launch plan by Thursday?", "reason": "Ada needs it"},
            {"kind": "meeting", "title": "Sync with Ada", "project": "nope", "assignee": null,
             "priority": null, "due": null, "task": null, "status": null,
             "start": "2026-11-18T14:00", "minutes": 30, "quote": null, "reason": "a sync"},
            {"kind": "task_change", "title": "Mark the plan done", "project": null,
             "assignee": null, "priority": null, "due": null, "task": "XYZ-1",
             "status": "done", "start": null, "minutes": null, "quote": null, "reason": "r"},
            {"kind": "task_change", "title": "Finish the plan", "project": null,
             "assignee": null, "priority": null, "due": null, "task": "lau-7",
             "status": "done", "start": null, "minutes": null, "quote": null, "reason": "r"}
        ]});
        let items = interpret_items(&answer, &email(), &ctx()).unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].due, Some("2026-11-19".parse().unwrap()));
        assert_eq!(items[0].project.as_deref(), Some("launch"));
        assert_eq!(items[1].project, None, "unknown project dropped");
        assert_eq!(
            items[1].start.unwrap().to_rfc3339(),
            "2026-11-18T14:00:00+01:00"
        );
        assert_eq!(
            items[2].kind,
            ItemKind::Task,
            "an unknown task becomes a new one"
        );
        assert_eq!(items[2].status, None);
        assert_eq!(items[3].kind, ItemKind::TaskChange);
        assert_eq!(items[3].status, Some(TaskStatus::Done));
    }
}
