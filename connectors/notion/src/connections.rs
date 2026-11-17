//! Calendar connections (ADR 0039): a row of a Calendar connections
//! database describes one outgoing calendar.
//!
//! Fixed property names, matched without regard to case: the title,
//! `Person` (people: whom it is for), `Provider` (`Google` or `Link`),
//! `Calendar` (the Google calendar's id), `Projects` (options, a relation
//! to project pages, or names), `People` (people: entries any of them
//! attends), `Kinds` (options: Meeting, Time off, Deadline, Other),
//! `Access` (`Read only` or `Read and write`), `Link` (a URL Atrium fills
//! in) and `Atrium` (the text Atrium writes back).

use atrium_core::model::{ContainerRef, EventKind, PersonId, ProjectId, SourceRef};

use crate::api::{Page, PropertyValue};
use crate::engine::events::infer_kind;
use crate::engine::{Directory, UNRESOLVED_USER_PREFIX};
use crate::schema::{Schema, normalize_id};
use crate::series::{STATUS, find, text, value};

pub const PERSON: &[&str] = &["person", "owner", "for"];
pub const PROVIDER: &[&str] = &["provider", "type"];
pub const CALENDAR: &[&str] = &["calendar", "calendar id"];
pub const PROJECTS: &[&str] = &["projects", "project"];
pub const PEOPLE: &[&str] = &["people", "attendees"];
pub const KINDS: &[&str] = &["kinds", "kind"];
pub const ACCESS: &[&str] = &["access"];
pub const LINK: &[&str] = &["link", "subscribe link"];

/// Where a connection sends entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Google,
    /// A subscribe link (an ICS feed).
    Link,
}

/// One row, read.
#[derive(Debug, Clone)]
pub struct ConnectionRow {
    pub source: SourceRef,
    pub name: String,
    pub person: Vec<PersonId>,
    pub provider: Option<Provider>,
    /// The Google calendar id.
    pub calendar: Option<String>,
    pub projects: Vec<ProjectId>,
    pub people: Vec<PersonId>,
    pub kinds: Vec<EventKind>,
    pub two_way: bool,
    /// The `Link` URL now.
    pub link: Option<String>,
    /// The database's link property, if it has one.
    pub link_property: Option<String>,
    /// The database's `Atrium` property and its text now, if it has one.
    pub status: Option<(String, String)>,
    /// What is wrong with the row, if anything.
    pub problem: Option<String>,
}

fn people(account: &str, v: Option<&PropertyValue>, dir: &Directory) -> Vec<PersonId> {
    match v {
        Some(PropertyValue::People(us)) => us
            .iter()
            .map(|u| {
                dir.person_for_user(account, &u.id)
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| format!("{UNRESOLVED_USER_PREFIX}{}", normalize_id(&u.id)))
            })
            .collect(),
        Some(other) => text(Some(other))
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| {
                dir.person_by_name(n)
                    .map_or_else(|| n.to_owned(), |p| p.id.clone())
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Reads one row of the connections database `container`.
pub fn read(
    page: &Page,
    container: &ContainerRef,
    schema: &Schema,
    dir: &Directory,
) -> ConnectionRow {
    let account = container.account.as_str();
    let mut problems: Vec<String> = Vec::new();
    let provider_text = text(value(page, schema, PROVIDER)).to_lowercase();
    let calendar = Some(text(value(page, schema, CALENDAR))).filter(|c| !c.is_empty());
    let provider = if provider_text.contains("google") {
        Some(Provider::Google)
    } else if provider_text.contains("link")
        || provider_text.contains("ics")
        || provider_text.contains("subscri")
    {
        Some(Provider::Link)
    } else if provider_text.is_empty() {
        // A calendar id alone means Google; nothing means a link.
        Some(if calendar.is_some() {
            Provider::Google
        } else {
            Provider::Link
        })
    } else {
        problems.push(format!("Provider {provider_text:?} is not Google or Link."));
        None
    };
    if provider == Some(Provider::Google) && calendar.is_none() {
        problems.push("Set Calendar: the id of the Google calendar to fill (in its settings, under Integrate calendar).".into());
    }

    let mut projects = Vec::new();
    match value(page, schema, PROJECTS) {
        Some(PropertyValue::Relation { ids, .. }) => {
            for id in ids {
                match dir.project_for_page(account, id) {
                    Some(p) => projects.push(p.id.clone()),
                    None => problems.push("Projects links a page that is not a project.".into()),
                }
            }
        }
        Some(
            v @ (PropertyValue::MultiSelect(_)
            | PropertyValue::Select(_)
            | PropertyValue::RichText(_)),
        ) => {
            let names: Vec<String> = match v {
                PropertyValue::MultiSelect(os) => os.iter().map(|o| o.name.clone()).collect(),
                other => text(Some(other))
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect(),
            };
            for n in names {
                match dir.project_by_name(&n) {
                    Some(p) => projects.push(p.id.clone()),
                    None => {
                        problems.push(format!("Projects: {n:?} is not a project Atrium knows."))
                    }
                }
            }
        }
        _ => {}
    }

    let mut kinds = Vec::new();
    if let Some(v) = value(page, schema, KINDS) {
        let names: Vec<String> = match v {
            PropertyValue::MultiSelect(os) => os.iter().map(|o| o.name.clone()).collect(),
            other => text(Some(other))
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        };
        for n in names {
            let k = match n.to_lowercase().as_str() {
                "other" | "others" => Some(EventKind::Other),
                "time off" | "time_off" => Some(EventKind::TimeOff),
                l => infer_kind(l),
            };
            match k {
                Some(k) if !kinds.contains(&k) => kinds.push(k),
                Some(_) => {}
                None => problems.push(format!(
                    "Kinds: {n:?} is not Meeting, Time off, Deadline or Other."
                )),
            }
        }
    }
    if kinds.is_empty() {
        kinds.push(EventKind::Meeting);
    }

    let access = text(value(page, schema, ACCESS)).to_lowercase();
    let two_way = match value(page, schema, ACCESS) {
        Some(PropertyValue::Checkbox(b)) => *b,
        _ => access.contains("write") || access.contains("edit") || access.contains("two"),
    };
    if two_way && provider == Some(Provider::Link) {
        problems
            .push("A subscribe link is read-only; set Access to Read only, or use Google.".into());
    }

    ConnectionRow {
        source: SourceRef {
            container: container.clone(),
            external_id: normalize_id(&page.id),
        },
        name: Some(page.title())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "Untitled".into()),
        person: people(account, value(page, schema, PERSON), dir),
        provider,
        calendar,
        projects,
        people: people(account, value(page, schema, PEOPLE), dir),
        kinds,
        two_way,
        link: Some(text(value(page, schema, LINK))).filter(|l| !l.is_empty()),
        link_property: find(schema, LINK).map(str::to_owned),
        status: find(schema, STATUS).map(|p| (p.to_owned(), text(value(page, schema, STATUS)))),
        problem: (!problems.is_empty()).then(|| problems.join(" ")),
    }
}
