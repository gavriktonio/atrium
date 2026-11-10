//! `guess_task_properties`: captured text → a [`TaskDraft`] plus one
//! [`FieldGuess`] per field (title, project, target, assignees, priority,
//! due), each with confidence, reason and alternatives, and notes for the
//! task page written from the context.
//!
//! The model picks from the project registry and people directory (enums in
//! the schema) and quotes the deadline phrase; Rust validates ids, keeps
//! only assignees the project can take ([`Project::people`]), fills the
//! default target and resolves the due date ([`crate::dates`]).

use atrium_core::capture::CapturePayload;
use atrium_core::context::{KnowledgeBase, SearchHit, SearchQuery};
use atrium_core::model::{ContainerRef, Person, PersonId, Priority, Project, TaskDraft};
use atrium_core::suggestion::FieldGuess;
use atrium_core::{Error, Result};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::prompts::{self, GUESS_TASK_PROPERTIES_V2};
use crate::router::Router;
use crate::{JsonRequest, dates};

pub const TEMPLATE: &str = GUESS_TASK_PROPERTIES_V2.id;

/// Longest task notes kept from the model, in characters.
const MAX_NOTES: usize = 2_000;

pub struct GuessInput<'a> {
    pub capture: &'a CapturePayload,
    /// Each project's `people` are who can be assigned a task in it.
    pub projects: &'a [Project],
    pub people: &'a [Person],
    /// Extra context (related notes and pages), if available.
    pub kb: Option<&'a dyn KnowledgeBase>,
    /// The user's own person id, for "can you…" and notes to self.
    pub me: Option<&'a PersonId>,
    /// The user's time zone, for resolving relative dates.
    pub timezone: Tz,
}

#[derive(Debug, Clone)]
pub struct GuessOutcome {
    pub draft: TaskDraft,
    pub guesses: Vec<FieldGuess>,
    /// Which provider answered (`ollama`, `codex`, `openai`, ...).
    pub provider: String,
    pub template: String,
    pub latency_ms: u64,
}

impl GuessOutcome {
    pub fn guess(&self, field: &str) -> Option<&FieldGuess> {
        self.guesses.iter().find(|g| g.field == field)
    }
}

/// `notion:work/abc123`: how targets are named in the prompt and schema.
pub fn container_key(c: &ContainerRef) -> String {
    format!("{}:{}/{}", c.connector, c.account, c.container_id)
}

pub async fn guess_task_properties(
    router: &Router,
    input: &GuessInput<'_>,
) -> Result<GuessOutcome> {
    let req = prepare(input).await;
    let routed = router.complete_json(&req).await?;
    let mut out = interpret(input, &routed.value)?;
    out.provider = routed.provider;
    out.latency_ms = routed.latency.as_millis() as u64;
    Ok(out)
}

/// The request the model gets for `input`, knowledge base snippets
/// included. The hub's debug route shows it as is.
pub async fn prepare(input: &GuessInput<'_>) -> JsonRequest {
    let snippets = match input.kb {
        Some(kb) => search_context(kb, input.capture).await,
        None => Vec::new(),
    };
    build_request(input, &snippets)
}

async fn search_context(kb: &dyn KnowledgeBase, c: &CapturePayload) -> Vec<SearchHit> {
    let mut text = c.selection.clone();
    if let Some(t) = &c.window_title {
        text.push(' ');
        text.push_str(t);
    }
    let q = SearchQuery {
        text,
        limit: 5,
        ..Default::default()
    };
    kb.search(&q).await.unwrap_or_else(|e| {
        tracing::warn!("guess_task_properties: knowledge base search failed: {e}");
        Vec::new()
    })
}

fn or_dash(s: Option<&str>) -> &str {
    match s {
        Some(s) if !s.trim().is_empty() => s,
        _ => "-",
    }
}

fn list(items: &[String]) -> String {
    items.join(", ")
}

/// Projects the model may choose: those with somewhere to put the task.
fn candidates<'a>(input: &GuessInput<'a>) -> impl Iterator<Item = &'a Project> {
    input
        .projects
        .iter()
        .filter(|p| !p.task_containers.is_empty())
}

/// Target keys the model chooses between. A project with one task database
/// needs no choice, so only projects with several contribute; a database
/// shared by projects is listed once.
fn target_choices(input: &GuessInput<'_>) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in candidates(input)
        .filter(|p| p.task_containers.len() > 1)
        .flat_map(|p| p.task_containers.iter().map(container_key))
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

pub fn build_request(input: &GuessInput<'_>, snippets: &[SearchHit]) -> JsonRequest {
    let c = input.capture;
    let today = dates::local_today(c.captured_at, input.timezone);

    let projects = candidates(input)
        .map(|p| {
            let mut line = format!(
                "- id: {} | name: {} | aliases: {} | keywords: {} | assignable: {}",
                p.id,
                p.name,
                list(&p.aliases),
                list(&p.keywords),
                list(&p.people),
            );
            if p.task_containers.len() > 1 {
                let targets: Vec<String> = p.task_containers.iter().map(container_key).collect();
                line.push_str(&format!(" | targets: {}", targets.join(", ")));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    let people = input
        .people
        .iter()
        .map(|p| {
            format!(
                "- id: {} | name: {} | aliases: {} | emails: {}",
                p.id,
                p.name,
                list(&p.aliases),
                list(&p.emails)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let me = input
        .me
        .and_then(|id| input.people.iter().find(|p| &p.id == id))
        .map(|p| format!("{} ({})", p.id, p.name))
        .unwrap_or_else(|| "unknown".into());
    let snippets = if snippets.is_empty() {
        "-".to_string()
    } else {
        snippets
            .iter()
            .map(|h| {
                format!(
                    "- [{}] {} (project: {}): {}",
                    h.document_id,
                    h.title,
                    or_dash(h.project.as_deref()),
                    h.snippet.replace('\n', " ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let captured_at = c
        .captured_at
        .with_timezone(&input.timezone)
        .format("%Y-%m-%d %H:%M %Z")
        .to_string();
    let today_s = today.to_string();
    let weekday = format!("{}", today.format("%A"));
    let user = prompts::render(
        GUESS_TASK_PROPERTIES_V2.user,
        &[
            ("captured_at", &captured_at),
            ("today", &today_s),
            ("weekday", &weekday),
            ("app", or_dash(c.app_name.as_deref())),
            ("window_title", or_dash(c.window_title.as_deref())),
            ("url", or_dash(c.link())),
            ("context_before", or_dash(c.context_before.as_deref())),
            ("selection", &c.selection),
            ("context_after", or_dash(c.context_after.as_deref())),
            ("me", &me),
            ("people", or_dash(Some(&people))),
            ("projects", or_dash(Some(&projects))),
            ("snippets", &snippets),
        ],
    );
    JsonRequest::new(
        TEMPLATE,
        GUESS_TASK_PROPERTIES_V2.system,
        user,
        schema(input),
    )
}

fn nullable_enum(values: &[String]) -> Value {
    if values.is_empty() {
        json!({"type": "null"})
    } else {
        json!({"anyOf": [{"type": "string", "enum": values}, {"type": "null"}]})
    }
}

fn string_enum(values: &[String]) -> Value {
    if values.is_empty() {
        // Strict schemas need some type; an empty list is the only valid value.
        json!({"type": "string", "enum": ["-"]})
    } else {
        json!({"type": "string", "enum": values})
    }
}

fn field(value: Value, alternative: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "value": value,
            "confidence": {"type": "number"},
            "reason": {"type": "string"},
            "alternatives": {"type": "array", "items": alternative},
        },
        "required": ["value", "confidence", "reason", "alternatives"],
        "additionalProperties": false,
    })
}

/// JSON schema for the model's answer. Compatible with OpenAI strict mode
/// (every property required, no extra properties) and Ollama's `format`.
pub fn schema(input: &GuessInput<'_>) -> Value {
    let project_ids: Vec<String> = candidates(input).map(|p| p.id.clone()).collect();
    let targets = target_choices(input);
    let people: Vec<String> = input.people.iter().map(|p| p.id.clone()).collect();
    let priorities: Vec<String> = ["urgent", "high", "medium", "low"].map(String::from).into();
    json!({
        "type": "object",
        "properties": {
            "title": field(json!({"type": "string"}), json!({"type": "string"})),
            "project": field(nullable_enum(&project_ids), string_enum(&project_ids)),
            "target": field(nullable_enum(&targets), string_enum(&targets)),
            "assignees": field(
                json!({"type": "array", "items": string_enum(&people)}),
                string_enum(&people),
            ),
            "priority": field(nullable_enum(&priorities), string_enum(&priorities)),
            "body": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            "due": {
                "type": "object",
                "properties": {
                    "phrase": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "confidence": {"type": "number"},
                    "reason": {"type": "string"},
                },
                "required": ["phrase", "confidence", "reason"],
                "additionalProperties": false,
            },
        },
        "required": ["title", "project", "target", "assignees", "priority", "due", "body"],
        "additionalProperties": false,
    })
}

#[derive(Debug, Deserialize)]
struct RawField<T> {
    value: T,
    #[serde(default)]
    confidence: f32,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    alternatives: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawDue {
    phrase: Option<String>,
    #[serde(default)]
    confidence: f32,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct RawAnswer {
    title: RawField<String>,
    project: RawField<Option<String>>,
    target: RawField<Option<String>>,
    assignees: RawField<Vec<String>>,
    priority: RawField<Option<String>>,
    due: RawDue,
    #[serde(default)]
    body: Option<String>,
}

fn parse_priority(s: &str) -> Option<Priority> {
    serde_json::from_value(json!(s.to_lowercase())).ok()
}

fn reason(s: String) -> Option<String> {
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn clamp(c: f32) -> f32 {
    if c.is_nan() { 0.0 } else { c.clamp(0.0, 1.0) }
}

/// Validates the model's answer against the registry and builds the outcome.
pub fn interpret(input: &GuessInput<'_>, answer: &Value) -> Result<GuessOutcome> {
    let raw: RawAnswer = serde_json::from_value(answer.clone())
        .map_err(|e| Error::connector("ai", format!("guess_task_properties answer: {e}")))?;
    let c = input.capture;
    let mut guesses = Vec::new();

    // Title.
    let title = raw.title.value.trim().to_string();
    let title = if title.is_empty() {
        c.selection
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect()
    } else {
        title
    };
    guesses.push(FieldGuess {
        field: "title".into(),
        value: json!(title),
        confidence: clamp(raw.title.confidence),
        reason: reason(raw.title.reason),
        alternatives: raw
            .title
            .alternatives
            .into_iter()
            .map(Value::from)
            .collect(),
    });

    // Project: only ids the model was offered.
    let known_project = |id: &str| candidates(input).find(|p| p.id == id);
    let project = raw.project.value.as_deref().and_then(known_project);
    let project_alts: Vec<Value> = raw
        .project
        .alternatives
        .iter()
        .filter(|a| {
            known_project(a).is_some() && Some(a.as_str()) != project.map(|p| p.id.as_str())
        })
        .map(|a| json!(a))
        .collect();
    let project_conf = if project.is_none() && raw.project.value.is_some() {
        0.0
    } else {
        clamp(raw.project.confidence)
    };
    guesses.push(FieldGuess {
        field: "project".into(),
        value: json!(project.map(|p| &p.id)),
        confidence: project_conf,
        reason: reason(raw.project.reason),
        alternatives: project_alts,
    });

    // Target: must belong to the project; else the project's default.
    let target = project.and_then(|p| {
        let chosen = raw
            .target
            .value
            .as_deref()
            .and_then(|key| p.task_containers.iter().find(|tc| container_key(tc) == key));
        chosen.or(p.task_containers.first())
    });
    let target_from_model = project.is_some_and(|p| {
        raw.target
            .value
            .as_deref()
            .is_some_and(|key| p.task_containers.iter().any(|tc| container_key(tc) == key))
    });
    let (target_conf, target_reason) = match (target, target_from_model) {
        (Some(_), true) => (
            clamp(raw.target.confidence).min(project_conf.max(0.01)),
            reason(raw.target.reason),
        ),
        (Some(_), false) => {
            let only = project.is_some_and(|p| p.task_containers.len() == 1);
            let why = if only {
                "project's only task database"
            } else {
                "project's default task database"
            };
            (project_conf, Some(why.into()))
        }
        (None, _) => (0.0, None),
    };
    let target_alts: Vec<Value> = project
        .map(|p| {
            p.task_containers
                .iter()
                .filter(|tc| Some(*tc) != target)
                .map(|tc| json!(tc))
                .collect()
        })
        .unwrap_or_default();
    guesses.push(FieldGuess {
        field: "target".into(),
        value: json!(target),
        confidence: target_conf,
        reason: target_reason,
        alternatives: target_alts,
    });

    // Assignees: only known people the project can take, no duplicates.
    // Without a project nobody can be assigned.
    let assignable = |id: &str| {
        input.people.iter().any(|p| p.id == id)
            && project.is_some_and(|p| p.people.iter().any(|a| a == id))
    };
    let proposed = !raw.assignees.value.is_empty();
    let mut assignees: Vec<PersonId> = Vec::new();
    for a in raw.assignees.value {
        if assignable(&a) && !assignees.contains(&a) {
            assignees.push(a);
        }
    }
    let (assignee_conf, assignee_reason) = match project {
        _ if !proposed || !assignees.is_empty() => (
            clamp(raw.assignees.confidence),
            reason(raw.assignees.reason),
        ),
        Some(p) => (0.0, Some(format!("not assignable in {}", p.name))),
        None => (0.0, Some("no project to assign in".into())),
    };
    guesses.push(FieldGuess {
        field: "assignees".into(),
        value: json!(assignees),
        confidence: assignee_conf,
        reason: assignee_reason,
        alternatives: raw
            .assignees
            .alternatives
            .iter()
            .filter(|a| assignable(a) && !assignees.contains(a))
            .map(|a| json!([a]))
            .collect(),
    });

    // Priority.
    let priority = raw.priority.value.as_deref().and_then(parse_priority);
    guesses.push(FieldGuess {
        field: "priority".into(),
        value: json!(priority),
        confidence: clamp(raw.priority.confidence),
        reason: reason(raw.priority.reason),
        alternatives: raw
            .priority
            .alternatives
            .iter()
            .filter_map(|a| parse_priority(a))
            .filter(|a| Some(*a) != priority)
            .map(|a| json!(a))
            .collect(),
    });

    // Due: resolved here, never by the model.
    let today = dates::local_today(c.captured_at, input.timezone);
    let phrase = raw
        .due
        .phrase
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    // The phrase must be quoted from the captured text, not invented.
    let quoted = phrase.is_some_and(|p| phrase_in_capture(p, c));
    let due = phrase
        .filter(|_| quoted)
        .and_then(|p| dates::resolve(p, today));
    let (due_conf, due_reason) = match (phrase, due) {
        (Some(p), _) if !quoted => (0.0, Some(format!("\"{p}\" is not in the captured text"))),
        (Some(p), Some(d)) => (
            clamp(raw.due.confidence),
            Some(format!(
                "\"{p}\" → {} {}",
                d.format("%a"),
                d.format("%-d %b")
            )),
        ),
        (Some(p), None) => (0.0, Some(format!("could not resolve \"{p}\""))),
        (None, _) => (clamp(raw.due.confidence), reason(raw.due.reason)),
    };
    guesses.push(FieldGuess {
        field: "due".into(),
        value: json!(due),
        confidence: due_conf,
        reason: due_reason,
        alternatives: Vec::new(),
    });

    let draft = TaskDraft {
        title,
        target: target.cloned(),
        status: None,
        priority,
        due,
        project: project.map(|p| p.id.clone()),
        assignees,
        body: raw
            .body
            .map(|b| b.trim().chars().take(MAX_NOTES).collect::<String>())
            .filter(|b| !b.is_empty()),
        source_link: c.link().map(String::from),
        ..TaskDraft::default()
    };
    Ok(GuessOutcome {
        draft,
        guesses,
        provider: String::new(),
        template: TEMPLATE.into(),
        latency_ms: 0,
    })
}

/// Lower-cased words separated by single spaces, padded so that matching
/// respects word boundaries.
fn normalise(s: &str) -> String {
    let words: Vec<String> = s
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    format!(" {} ", words.join(" "))
}

/// Whether `phrase` occurs in the selection or the text around it
/// (case-, punctuation- and whitespace-insensitive).
fn phrase_in_capture(phrase: &str, c: &CapturePayload) -> bool {
    let needle = normalise(phrase);
    if needle.trim().is_empty() {
        return false;
    }
    [
        Some(&c.selection),
        c.context_before.as_ref(),
        c.context_after.as_ref(),
    ]
    .into_iter()
    .flatten()
    .any(|text| normalise(text).contains(&needle))
}

/// Page body for a captured task: the notes (the model's, as the user left
/// them), then [`capture_body`]. Notes that already end with the capture
/// (drafts from before notes existed) are kept as they are.
pub fn body_with_capture(notes: Option<&str>, c: &CapturePayload) -> String {
    let capture = capture_body(c);
    match notes.map(str::trim).filter(|n| !n.is_empty()) {
        None => capture,
        Some(n) if n.ends_with(&capture) => n.to_owned(),
        Some(n) => format!("{n}\n\n{capture}"),
    }
}

/// The selection quoted, then where it came from (app, window, URL).
pub fn capture_body(c: &CapturePayload) -> String {
    let quoted = c
        .selection
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut from = Vec::new();
    if let Some(app) = &c.app_name {
        from.push(app.clone());
    }
    if let Some(w) = &c.window_title {
        from.push(w.clone());
    }
    let mut s = quoted;
    if !from.is_empty() {
        s.push_str(&format!("\n\nCaptured from {}", from.join(" — ")));
    }
    if let Some(url) = c.link() {
        s.push_str(&format!("\n{url}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::MockProvider;
    use atrium_core::capture::CaptureMethod;
    use std::sync::Arc;

    fn container(id: &str) -> ContainerRef {
        ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: id.into(),
        }
    }

    fn registry() -> (Vec<Project>, Vec<Person>) {
        let projects = vec![Project {
            id: "pixengine".into(),
            name: "PixEngine".into(),
            aliases: vec!["pix".into()],
            keywords: vec!["renderer".into()],
            page: None,
            task_containers: vec![container("tasks"), container("bugs")],
            calendar_containers: vec![],
            people: vec!["me".into(), "mara".into()],
        }];
        let people = vec![
            Person {
                id: "me".into(),
                name: "Alex".into(),
                aliases: vec![],
                emails: vec![],
                identities: vec![],
            },
            Person {
                id: "mara".into(),
                name: "Mara Lind".into(),
                aliases: vec!["Mara".into()],
                emails: vec![],
                identities: vec![],
            },
        ];
        (projects, people)
    }

    fn capture() -> CapturePayload {
        CapturePayload {
            selection: "Mara: please fix the shadow flicker before Friday, it blocks the demo"
                .into(),
            context_before: None,
            context_after: None,
            app_name: Some("Slack".into()),
            bundle_id: None,
            window_title: Some("#pix-dev".into()),
            url: None,
            method: CaptureMethod::Accessibility,
            // Wednesday 2026-11-11, 10:00 in Berlin.
            captured_at: "2026-11-11T09:00:00Z".parse().unwrap(),
        }
    }

    fn answer() -> Value {
        json!({
            "title": {"value": "Fix shadow flicker", "confidence": 0.9, "reason": "the ask", "alternatives": []},
            "project": {"value": "pixengine", "confidence": 0.8, "reason": "#pix-dev", "alternatives": []},
            "target": {"value": "notion:work/bugs", "confidence": 0.7, "reason": "a bug", "alternatives": []},
            "assignees": {"value": ["mara", "mara"], "confidence": 0.8, "reason": "asked", "alternatives": ["me"]},
            "priority": {"value": "high", "confidence": 0.7, "reason": "blocks the demo", "alternatives": ["urgent"]},
            "due": {"phrase": "before Friday", "confidence": 0.9, "reason": "stated"},
            "body": "  The flicker blocks the investor demo.  "
        })
    }

    #[tokio::test]
    async fn end_to_end_with_mock_provider() {
        let (projects, people) = registry();
        let cap = capture();
        let me = "me".to_string();
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: None,
            me: Some(&me),
            timezone: chrono_tz::Europe::Berlin,
        };
        let mock = Arc::new(MockProvider::fixed("ollama", answer()).local());
        let router = Router::new(vec![mock.clone()]);
        let out = guess_task_properties(&router, &input).await.unwrap();

        assert_eq!(out.provider, "ollama");
        assert_eq!(out.draft.title, "Fix shadow flicker");
        assert_eq!(out.draft.project.as_deref(), Some("pixengine"));
        assert_eq!(out.draft.target, Some(container("bugs")));
        assert_eq!(out.draft.assignees, vec!["mara".to_string()]);
        assert_eq!(out.draft.priority, Some(Priority::High));
        assert_eq!(out.draft.due, chrono::NaiveDate::from_ymd_opt(2026, 11, 13));
        assert_eq!(
            out.draft.body.as_deref(),
            Some("The flicker blocks the investor demo.")
        );
        assert!(out.guess("project").unwrap().alternatives.is_empty());
        assert_eq!(
            out.guess("priority").unwrap().alternatives,
            vec![json!("urgent")]
        );
        assert!(
            out.guess("due")
                .unwrap()
                .reason
                .as_deref()
                .unwrap()
                .contains("Fri 13 Nov")
        );

        let req = mock.last_request().unwrap();
        assert!(req.user.contains("Wednesday"));
        assert!(req.user.contains("notion:work/bugs"));
        assert_eq!(
            req.schema["properties"]["project"]["properties"]["value"]["anyOf"][0]["enum"][0],
            "pixengine"
        );
    }

    #[test]
    fn shared_targets_and_app_bundle_urls() {
        let (mut projects, people) = registry();
        let mut other = projects[0].clone();
        other.id = "other".into();
        other.task_containers = vec![container("tasks"), container("other")];
        let mut single = projects[0].clone();
        single.id = "single".into();
        single.task_containers = vec![container("single")];
        let mut nowhere = projects[0].clone();
        nowhere.id = "nowhere".into();
        nowhere.task_containers = vec![];
        projects.extend([other, single, nowhere]);
        let mut cap = capture();
        cap.url = Some("file:///Applications/Notes.app/Contents/Resources/index.html".into());
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: None,
            me: None,
            timezone: chrono_tz::UTC,
        };
        let req = build_request(&input, &[]);
        assert_eq!(
            req.schema["properties"]["target"]["properties"]["value"]["anyOf"][0]["enum"],
            json!(["notion:work/tasks", "notion:work/bugs", "notion:work/other"])
        );
        assert_eq!(
            req.schema["properties"]["project"]["properties"]["value"]["anyOf"][0]["enum"],
            json!(["pixengine", "other", "single"])
        );
        assert!(req.user.contains("URL: -"));
        assert!(!req.user.contains("nowhere"));
        assert!(!req.user.contains("notion:work/single"));
        let out = interpret(&input, &answer()).unwrap();
        assert_eq!(out.draft.source_link, None);
        assert!(!out.draft.body.unwrap().contains("Notes.app"));

        // A single-target project gets its database without the model.
        let mut a = answer();
        a["project"]["value"] = json!("single");
        a["target"]["value"] = json!(null);
        let out = interpret(&input, &a).unwrap();
        assert_eq!(out.draft.target, Some(container("single")));
        let g = out.guess("target").unwrap();
        assert_eq!(g.confidence, 0.8);
        assert_eq!(g.reason.as_deref(), Some("project's only task database"));

        // A project with nowhere to put the task is not a choice.
        a["project"]["value"] = json!("nowhere");
        let out = interpret(&input, &a).unwrap();
        assert_eq!(out.draft.project, None);
        assert_eq!(out.draft.target, None);
    }

    #[test]
    fn notes_come_before_the_capture_once() {
        let cap = capture();
        let quoted = capture_body(&cap);
        assert_eq!(body_with_capture(None, &cap), quoted);
        assert_eq!(body_with_capture(Some("  "), &cap), quoted);
        let body = body_with_capture(Some("Blocks the demo."), &cap);
        assert_eq!(body, format!("Blocks the demo.\n\n{quoted}"));
        assert_eq!(body_with_capture(Some(&body), &cap), body);
        assert_eq!(body_with_capture(Some(&quoted), &cap), quoted);
    }

    struct FakeKb;

    #[async_trait::async_trait]
    impl KnowledgeBase for FakeKb {
        async fn upsert(&self, _: atrium_core::context::Document) -> Result<()> {
            Ok(())
        }
        async fn delete(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn search(&self, q: &SearchQuery) -> Result<Vec<SearchHit>> {
            assert!(q.text.contains("shadow flicker"));
            Ok(vec![SearchHit {
                document_id: "notion:work/demo-plan".into(),
                title: "Demo plan".into(),
                snippet: "Investor demo on\nFriday uses the new renderer".into(),
                url: None,
                project: Some("pixengine".into()),
                score: 0.5,
            }])
        }
    }

    #[tokio::test]
    async fn knowledge_base_snippets_reach_the_prompt() {
        let (projects, people) = registry();
        let cap = capture();
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: Some(&FakeKb),
            me: None,
            timezone: chrono_tz::UTC,
        };
        let mock = Arc::new(MockProvider::fixed("ollama", answer()).local());
        guess_task_properties(&Router::new(vec![mock.clone()]), &input)
            .await
            .unwrap();
        let user = mock.last_request().unwrap().user;
        assert!(user.contains("Demo plan (project: pixengine): Investor demo on Friday"));
    }

    #[test]
    fn unknown_ids_are_dropped_and_target_defaults() {
        let (projects, people) = registry();
        let cap = capture();
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: None,
            me: None,
            timezone: chrono_tz::UTC,
        };
        let mut a = answer();
        a["target"]["value"] = json!(null);
        a["due"]["phrase"] = json!("soonish");
        let out = interpret(&input, &a).unwrap();
        assert_eq!(out.draft.target, Some(container("tasks")));
        assert_eq!(out.draft.due, None);
        assert_eq!(out.guess("due").unwrap().confidence, 0.0);

        a["assignees"]["value"] = json!(["mara", "nobody"]);
        let out = interpret(&input, &a).unwrap();
        assert_eq!(out.draft.assignees, vec!["mara".to_string()]);

        // Without a project nobody can be assigned.
        a["project"]["value"] = json!("ghost");
        let out = interpret(&input, &a).unwrap();
        assert_eq!(out.draft.project, None);
        assert_eq!(out.draft.target, None);
        assert!(out.draft.assignees.is_empty());
        let g = out.guess("assignees").unwrap();
        assert_eq!(g.confidence, 0.0);
        assert!(g.alternatives.is_empty());
    }

    #[test]
    fn assignees_must_be_assignable_in_the_project() {
        let (mut projects, mut people) = registry();
        people.push(Person {
            id: "jo".into(),
            name: "Jo".into(),
            aliases: vec![],
            emails: vec![],
            identities: vec![],
        });
        projects[0].people = vec!["mara".into()];
        let cap = capture();
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: None,
            me: None,
            timezone: chrono_tz::UTC,
        };
        let mut a = answer();
        a["assignees"]["value"] = json!(["me", "jo"]);
        a["assignees"]["alternatives"] = json!(["jo", "mara"]);
        let out = interpret(&input, &a).unwrap();
        assert!(out.draft.assignees.is_empty());
        let g = out.guess("assignees").unwrap();
        assert_eq!(g.confidence, 0.0);
        assert_eq!(g.reason.as_deref(), Some("not assignable in PixEngine"));
        assert_eq!(g.alternatives, vec![json!(["mara"])]);
    }

    #[test]
    fn fabricated_due_phrases_are_dropped() {
        let (projects, people) = registry();
        let mut cap = capture();
        cap.context_after = Some("Demo is   on\nMonday.".into());
        let input = GuessInput {
            capture: &cap,
            projects: &projects,
            people: &people,
            kb: None,
            me: None,
            timezone: chrono_tz::UTC,
        };
        let due_for = |phrase: &str| {
            let mut a = answer();
            a["due"]["phrase"] = json!(phrase);
            let out = interpret(&input, &a).unwrap();
            (out.draft.due, out.guess("due").unwrap().clone())
        };
        // Invented: not in the text, even though it would resolve.
        let (due, g) = due_for("tomorrow");
        assert_eq!(due, None);
        assert_eq!(g.confidence, 0.0);
        assert!(g.reason.unwrap().contains("not in the captured text"));
        assert_eq!(due_for("by Friday").0, None, "the text says before Friday");
        assert_eq!(due_for("fri").0, None, "partial words do not count");
        // Quoted, with different case, punctuation and whitespace.
        assert!(due_for("BEFORE friday").0.is_some());
        assert!(due_for("on Monday").0.is_some(), "from context_after");
    }
}
