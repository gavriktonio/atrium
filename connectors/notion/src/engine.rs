//! Applies a [`Mapping`] to one data source, in both directions:
//! Notion page → canonical [`Task`], and [`TaskDraft`]/[`TaskPatch`] →
//! Notion property payloads.
//!
//! Rules:
//! - Value maps work both ways. When several source values map to the same
//!   canonical value, writing picks the one listed first in the Notion schema
//!   (the order the user sees), then the remaining map keys alphabetically.
//! - With an empty value map, status and priority are inferred from option
//!   names and status groups (`To-do`, `In progress`, `Complete`).
//! - People resolve through [`Person::identities`] for this connector and
//!   account. Unknown Notion users read as `notion-user:<id>`, which is also
//!   accepted on write, so values round-trip.
//! - Relations to projects use the project's Notion page id
//!   ([`Project::page`]). A data source listed in a project's
//!   `task_containers` implies that project when the field is unmapped or empty.
//! - Passthrough properties, and mapped values that do not resolve to a
//!   canonical value, are kept in `Task::extra` under the property name.
//! - Every property no field is mapped to is also in `Task::properties` as
//!   a simple value, and can be written by name ([`props`]). The status
//!   option's own name is in `Task::status_option`, and a write can name
//!   any option instead of a canonical status.
//! - `size` reads like priority (value maps, or `quick`, `session` and
//!   `feature` from the option names). `parent` and `subtasks` are the two
//!   sides of the database's own relation (Notion's sub-items), read as the
//!   pages' normalised ids in the relation's order; writing `subtasks` in
//!   another order reorders them (ADR 0022).
//! - `blocked_by` and `blocking` are the two sides of the database's
//!   dependency relation (Notion's `Blocked by` / `Blocking`), read the
//!   same way; updates set `blocked_by` (ADR 0028), and a new task can
//!   also set `blocking` (ADR 0032).
//! - `waiting_on` names a text property for what a task waits for that is
//!   not a task. It stays an ordinary property, read and written by name;
//!   [`TaskMapper::properties_info`] marks it.

use atrium_core::api::{PropertyInfo, StatusOption};
use atrium_core::connector::TaskPatch;
use atrium_core::mapping::{FieldMapping, Mapping};
use atrium_core::model::{
    ContainerRef, Person, PersonId, Priority, Project, ProjectId, SourceRef, Task, TaskDraft,
    TaskSize, TaskStatus,
};
use atrium_core::{Error, Result};
use chrono::NaiveDate;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::api::{FormulaValue, Page, PropertyKind, PropertySchema, PropertyValue, write};
use crate::client::CONNECTOR_ID;
use crate::schema::{Schema, normalize_id, same_id};

pub mod events;
mod props;

/// The most pages Notion takes in one relation write.
const MAX_RELATION: usize = 100;

/// Prefix for Notion users that are not in the people directory.
pub const UNRESOLVED_USER_PREFIX: &str = "notion-user:";

/// People and projects known to the hub, used to resolve people and relations.
#[derive(Debug, Clone, Default)]
pub struct Directory {
    pub people: Vec<Person>,
    pub projects: Vec<Project>,
}

impl Directory {
    pub(crate) fn person_for_user(&self, account: &str, user_id: &str) -> Option<&Person> {
        self.people.iter().find(|p| {
            p.identities.iter().any(|i| {
                i.connector == CONNECTOR_ID
                    && i.account == account
                    && same_id(&i.external_id, user_id)
            })
        })
    }

    fn user_for_person(&self, account: &str, person: &str) -> Option<String> {
        if let Some(id) = person.strip_prefix(UNRESOLVED_USER_PREFIX) {
            return Some(normalize_id(id));
        }
        self.people
            .iter()
            .find(|p| p.id == person)?
            .identities
            .iter()
            .find(|i| i.connector == CONNECTOR_ID && i.account == account)
            .map(|i| normalize_id(&i.external_id))
    }

    pub(crate) fn person_by_name(&self, name: &str) -> Option<&Person> {
        self.people.iter().find(|p| {
            p.id.eq_ignore_ascii_case(name)
                || p.name.eq_ignore_ascii_case(name)
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
        })
    }

    pub(crate) fn project_for_page(&self, account: &str, page_id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| {
            p.page.as_ref().is_some_and(|s| {
                s.container.connector == CONNECTOR_ID
                    && s.container.account == account
                    && same_id(&s.external_id, page_id)
            })
        })
    }

    pub(crate) fn project_by_name(&self, name: &str) -> Option<&Project> {
        self.projects.iter().find(|p| {
            p.id.eq_ignore_ascii_case(name)
                || p.name.eq_ignore_ascii_case(name)
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
        })
    }

    /// The project a container implies: only when exactly one project
    /// lists it. A task database shared by several projects implies none.
    fn sole_project_for_container(&self, container: &ContainerRef) -> Option<&Project> {
        self.sole_project_by(container, |p| &p.task_containers)
    }

    /// Like [`Self::sole_project_for_container`], for calendar containers.
    fn sole_project_for_calendar(&self, container: &ContainerRef) -> Option<&Project> {
        self.sole_project_by(container, |p| &p.calendar_containers)
    }

    fn sole_project_by(
        &self,
        container: &ContainerRef,
        of: impl Fn(&Project) -> &Vec<ContainerRef>,
    ) -> Option<&Project> {
        let mut owners = self.projects.iter().filter(|p| {
            of(p).iter().any(|c| {
                c.connector == container.connector
                    && c.account == container.account
                    && same_id(&c.container_id, &container.container_id)
            })
        });
        match (owners.next(), owners.next()) {
            (Some(p), None) => Some(p),
            _ => None,
        }
    }
}

/// A mapping field bound to its property schema.
#[derive(Debug, Clone)]
struct Bound {
    field: &'static str,
    mapping: FieldMapping,
    schema: PropertySchema,
}

impl Bound {
    fn name(&self) -> &str {
        &self.schema.name
    }

    fn err(&self, msg: impl std::fmt::Display) -> Error {
        Error::Mapping(format!(
            "{} (property {:?}): {msg}",
            self.field, self.schema.name
        ))
    }

    fn writable(&self) -> Result<()> {
        if self.schema.kind.is_read_only() {
            Err(self.err(format!(
                "{} properties are read-only",
                self.schema.kind.type_name()
            )))
        } else {
            Ok(())
        }
    }

    /// Source values whose canonical value is `canonical`: schema order first,
    /// then the remaining map keys alphabetically.
    fn source_values_for(&self, canonical: &str) -> Vec<String> {
        let mapped: Vec<&String> = self
            .mapping
            .values
            .iter()
            .filter(|(_, v)| v.as_str() == canonical)
            .map(|(k, _)| k)
            .collect();
        let options = self.schema.kind.option_names();
        let mut out: Vec<String> = options
            .iter()
            .filter(|o| mapped.iter().any(|m| m.as_str() == **o))
            .map(|o| (*o).to_owned())
            .collect();
        for m in mapped {
            if !out.contains(m) {
                out.push(m.clone());
            }
        }
        out
    }

    fn status_group(&self, option: &str) -> Option<&str> {
        let PropertyKind::Status { options, groups } = &self.schema.kind else {
            return None;
        };
        let id = options.iter().find(|o| o.name == option)?.id.as_ref()?;
        groups
            .iter()
            .find(|g| g.option_ids.contains(id))
            .map(|g| g.name.as_str())
    }

    /// Encodes one option name for this property's type.
    fn encode_option(&self, name: &str) -> Result<Value> {
        match &self.schema.kind {
            PropertyKind::Select { .. } => Ok(json!({ "select": { "name": name } })),
            PropertyKind::Status { .. } => Ok(json!({ "status": { "name": name } })),
            PropertyKind::MultiSelect { .. } => Ok(json!({ "multi_select": [{ "name": name }] })),
            PropertyKind::RichText => Ok(json!({ "rich_text": write::rich_text(name) })),
            PropertyKind::Title => Ok(json!({ "title": write::rich_text(name) })),
            other => Err(self.err(format!(
                "cannot write a value into a {} property",
                other.type_name()
            ))),
        }
    }
}

fn kind_allowed(field: &str, kind: &PropertyKind) -> bool {
    use PropertyKind as K;
    match field {
        "title" => matches!(kind, K::Title | K::RichText | K::Formula { .. }),
        "status" => matches!(
            kind,
            K::Status { .. }
                | K::Select { .. }
                | K::MultiSelect { .. }
                | K::Checkbox
                | K::Formula { .. }
                | K::RichText
        ),
        "priority" | "size" => matches!(
            kind,
            K::Select { .. }
                | K::Status { .. }
                | K::MultiSelect { .. }
                | K::Formula { .. }
                | K::RichText
        ),
        "due" => matches!(kind, K::Date | K::Formula { .. } | K::Rollup),
        "project" => matches!(
            kind,
            K::Relation { .. }
                | K::Select { .. }
                | K::MultiSelect { .. }
                | K::Status { .. }
                | K::RichText
                | K::Formula { .. }
        ),
        "parent" | "subtasks" | "blocked_by" | "blocking" => matches!(kind, K::Relation { .. }),
        "waiting_on" => matches!(kind, K::RichText),
        "when" | "end" => matches!(kind, K::Date | K::Formula { .. } | K::Rollup),
        "kind" => matches!(
            kind,
            K::Select { .. }
                | K::Status { .. }
                | K::MultiSelect { .. }
                | K::Formula { .. }
                | K::RichText
        ),
        "location" => matches!(
            kind,
            K::RichText | K::Select { .. } | K::MultiSelect { .. } | K::Url | K::Formula { .. }
        ),
        "assignee" | "attendees" => matches!(
            kind,
            K::People
                | K::Select { .. }
                | K::MultiSelect { .. }
                | K::RichText
                | K::CreatedBy
                | K::Formula { .. }
        ),
        _ => false,
    }
}

pub(crate) fn canonical<T: DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(Value::String(s.to_owned())).ok()
}

pub(crate) fn canonical_name<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Guesses a canonical status from an option name and, for status
/// properties, its group. The group (`To-do`, `In progress`, `Complete`)
/// decides; the name only refines it to `blocked` or `cancelled`. Without a
/// group, the name alone decides.
pub fn infer_status(option: &str, group: Option<&str>) -> Option<TaskStatus> {
    let n = option.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let blocked = has(&["block", "waiting", "on hold", "paused", "stuck"]);
    let cancelled = has(&["cancel", "won't", "wont", "abandon", "dropped", "obsolete"]);
    match group.map(str::to_lowercase).as_deref() {
        Some("to-do") | Some("to do") => {
            return Some(if blocked {
                TaskStatus::Blocked
            } else {
                TaskStatus::Todo
            });
        }
        Some("in progress") => {
            return Some(if blocked {
                TaskStatus::Blocked
            } else {
                TaskStatus::InProgress
            });
        }
        Some("complete") => {
            return Some(if cancelled {
                TaskStatus::Cancelled
            } else {
                TaskStatus::Done
            });
        }
        _ => {}
    }
    if has(&[
        "not started",
        "to do",
        "todo",
        "to-do",
        "backlog",
        "inbox",
        "planned",
        "next up",
        "soon",
        "must be",
        "idea",
    ]) {
        Some(TaskStatus::Todo)
    } else if blocked {
        Some(TaskStatus::Blocked)
    } else if cancelled {
        Some(TaskStatus::Cancelled)
    } else if has(&[
        "done", "complete", "finished", "shipped", "closed", "resolved",
    ]) {
        Some(TaskStatus::Done)
    } else if has(&[
        "progress", "doing", "started", "active", "review", "wip", "working",
    ]) {
        Some(TaskStatus::InProgress)
    } else {
        None
    }
}

/// Guesses a canonical priority from an option name.
pub fn infer_priority(option: &str) -> Option<Priority> {
    let n = option.trim().to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    match n.as_str() {
        "p0" => return Some(Priority::Urgent),
        "p1" => return Some(Priority::High),
        "p2" => return Some(Priority::Medium),
        "p3" | "p4" => return Some(Priority::Low),
        _ => {}
    }
    // Words win over emoji: "🔥High" is high, a bare "🔥" is urgent.
    if has(&["urgent", "critical", "highest", "asap", "blocker"]) {
        Some(Priority::Urgent)
    } else if has(&["high", "important"]) {
        Some(Priority::High)
    } else if has(&["medium", "normal", "mid", "moderate"]) {
        Some(Priority::Medium)
    } else if has(&["low", "someday", "minor", "trivial"]) {
        Some(Priority::Low)
    } else if has(&["🔥"]) {
        Some(Priority::Urgent)
    } else {
        None
    }
}

/// Guesses a size from an option name: `Quick`, `Session` or `Feature`,
/// whatever the case, emoji or extra words.
pub fn infer_size(option: &str) -> Option<TaskSize> {
    let n = option.to_lowercase();
    if n.contains("quick") {
        Some(TaskSize::Quick)
    } else if n.contains("session") {
        Some(TaskSize::Session)
    } else if n.contains("feature") {
        Some(TaskSize::Feature)
    } else {
        None
    }
}

/// Option-like text of a value: select/status name, first multi-select
/// item, text, or a string formula.
fn option_names(value: &PropertyValue) -> Vec<String> {
    match value {
        PropertyValue::Select(Some(o)) | PropertyValue::Status(Some(o)) => vec![o.name.clone()],
        PropertyValue::MultiSelect(os) => os.iter().map(|o| o.name.clone()).collect(),
        PropertyValue::Title(t) | PropertyValue::RichText(t) => {
            let s = crate::api::plain_text(t);
            if s.is_empty() { vec![] } else { vec![s] }
        }
        PropertyValue::Formula(FormulaValue::String(Some(s))) if !s.is_empty() => vec![s.clone()],
        _ => vec![],
    }
}

/// A relation's page ids, normalised, in its order.
fn relation_ids(value: &PropertyValue) -> Vec<String> {
    match value {
        PropertyValue::Relation { ids, .. } => ids.iter().map(|i| normalize_id(i)).collect(),
        _ => Vec::new(),
    }
}

fn is_empty(value: &PropertyValue) -> bool {
    match value.simplify() {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Bool(_) => false,
        _ => false,
    }
}

/// The mapping engine for one data source.
#[derive(Debug, Clone)]
pub struct TaskMapper {
    container: ContainerRef,
    schema: Schema,
    title: Option<Bound>,
    status: Option<Bound>,
    priority: Option<Bound>,
    due: Option<Bound>,
    project: Option<Bound>,
    assignee: Option<Bound>,
    size: Option<Bound>,
    parent: Option<Bound>,
    subtasks: Option<Bound>,
    blocked_by: Option<Bound>,
    blocking: Option<Bound>,
    /// Text for what a task waits for that is not a task. Unlike the
    /// fields above it stays in `Task::properties` and is written by name;
    /// only the property list marks it (ADR 0032).
    waiting_on: Option<Bound>,
    passthrough: Vec<String>,
    /// Properties the apps show on every task, even when empty.
    pinned: Vec<String>,
    /// Properties left out of `Task::properties` and never written by name
    /// (the Atrium key property).
    hidden: Vec<String>,
    warnings: Vec<String>,
}

impl TaskMapper {
    /// Binds `mapping` to `schema`. Fails if a mapped property is missing,
    /// has an incompatible type, or maps to an unknown canonical value.
    /// Softer problems (unknown option names, missing passthrough
    /// properties) are collected in [`TaskMapper::warnings`].
    pub fn new(container: ContainerRef, mapping: &Mapping, schema: Schema) -> Result<Self> {
        let mut warnings = Vec::new();
        let mut bind = |field: &'static str, fm: &Option<FieldMapping>| -> Result<Option<Bound>> {
            let Some(fm) = fm else { return Ok(None) };
            let prop = schema.get(&fm.property).ok_or_else(|| {
                Error::Mapping(format!(
                    "{field}: property {:?} not found in data source {:?}",
                    fm.property, schema.name
                ))
            })?;
            if !kind_allowed(field, &prop.kind) {
                return Err(Error::Mapping(format!(
                    "{field}: property {:?} has type {}, which cannot hold a {field}",
                    fm.property,
                    prop.kind.type_name()
                )));
            }
            // Sub-items and dependencies relate the database to itself.
            if let PropertyKind::Relation {
                data_source_id: Some(other),
                ..
            } = &prop.kind
                && !same_id(other, &schema.data_source_id)
            {
                let what = match field {
                    "parent" | "subtasks" => Some("sub-item"),
                    "blocked_by" | "blocking" => Some("dependency"),
                    _ => None,
                };
                if let Some(what) = what {
                    return Err(Error::Mapping(format!(
                        "{field}: property {:?} relates to another data source; it has to be the database's own {what} relation",
                        fm.property
                    )));
                }
            }
            for (source, canon) in &fm.values {
                let ok = match field {
                    "status" => canonical::<TaskStatus>(canon).is_some(),
                    "priority" => canonical::<Priority>(canon).is_some(),
                    "size" => canonical::<TaskSize>(canon).is_some(),
                    _ => true,
                };
                if !ok {
                    return Err(Error::Mapping(format!(
                        "{field}: {canon:?} is not a canonical {field} value"
                    )));
                }
                let options = prop.kind.option_names();
                let is_bool = matches!(prop.kind, PropertyKind::Checkbox);
                if !options.is_empty() && !options.contains(&source.as_str()) {
                    warnings.push(format!(
                        "{field}: {source:?} is not an option of {:?}",
                        fm.property
                    ));
                } else if is_bool && source != "true" && source != "false" {
                    warnings.push(format!(
                        "{field}: checkbox values must be \"true\" or \"false\""
                    ));
                }
            }
            Ok(Some(Bound {
                field,
                mapping: fm.clone(),
                schema: prop.clone(),
            }))
        };
        let f = &mapping.fields;
        let mut title = bind("title", &f.title)?;
        let status = bind("status", &f.status)?;
        let priority = bind("priority", &f.priority)?;
        let due = bind("due", &f.due)?;
        let project = bind("project", &f.project)?;
        let assignee = bind("assignee", &f.assignee)?;
        let size = bind("size", &f.size)?;
        let parent = bind("parent", &f.parent)?;
        let subtasks = bind("subtasks", &f.subtasks)?;
        let blocked_by = bind("blocked_by", &f.blocked_by)?;
        let blocking = bind("blocking", &f.blocking)?;
        let waiting_on = bind("waiting_on", &f.waiting_on)?;
        if title.is_none() {
            // Every data source has exactly one title property.
            title = schema.title_property().map(|p| Bound {
                field: "title",
                mapping: FieldMapping {
                    property: p.name.clone(),
                    values: Default::default(),
                    relation: None,
                    people: false,
                },
                schema: p.clone(),
            });
        }
        for p in &mapping.passthrough {
            if schema.get(p).is_none() {
                warnings.push(format!("passthrough: property {p:?} not found"));
            }
        }
        for p in &mapping.pinned {
            if schema.get(p).is_none() {
                warnings.push(format!("pinned: property {p:?} not found"));
            }
        }
        Ok(Self {
            container,
            title,
            status,
            priority,
            due,
            project,
            assignee,
            size,
            parent,
            subtasks,
            blocked_by,
            blocking,
            waiting_on,
            passthrough: mapping.passthrough.clone(),
            pinned: mapping.pinned.clone(),
            hidden: Vec::new(),
            warnings,
            schema,
        })
    }

    /// Leaves `names` out of `Task::properties` and property writes.
    pub fn hide(&mut self, names: impl IntoIterator<Item = String>) {
        self.hidden.extend(names);
    }

    fn bounds(&self) -> impl Iterator<Item = &Bound> {
        [
            &self.title,
            &self.status,
            &self.priority,
            &self.due,
            &self.project,
            &self.assignee,
            &self.size,
            &self.parent,
            &self.subtasks,
            &self.blocked_by,
            &self.blocking,
        ]
        .into_iter()
        .flatten()
    }

    /// The canonical field mapped to property `name`.
    fn mapped_field(&self, name: &str) -> Option<&'static str> {
        self.bounds().find(|b| b.name() == name).map(|b| b.field)
    }

    /// The options the status field can take, in schema order, each with
    /// the canonical status it reads as. Empty for a checkbox or text status.
    pub fn statuses(&self) -> Vec<StatusOption> {
        let Some(b) = &self.status else {
            return Vec::new();
        };
        props::options(&b.schema.kind, |name| {
            if b.mapping.values.is_empty() {
                infer_status(name, b.status_group(name))
            } else {
                b.mapping.values.get(name).and_then(|c| canonical(c))
            }
        })
    }

    /// Every property but hidden ones, in schema order.
    pub fn properties_info(&self) -> Vec<PropertyInfo> {
        let statuses = self.statuses();
        self.schema
            .properties
            .iter()
            .filter(|p| !self.hidden.contains(&p.name))
            .map(|p| {
                let field = self.mapped_field(&p.name);
                let mut info = props::info(p, field);
                if field == Some("status") {
                    info.options = statuses.clone();
                }
                // Still written by name, but the app shows it with the
                // tasks a task waits for.
                if self.waiting_on.as_ref().is_some_and(|b| b.name() == p.name) {
                    info.field = Some("waiting_on".to_owned());
                }
                info.pinned = self.pinned.contains(&p.name);
                info
            })
            .collect()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Whether a task here can move to another project: the project field
    /// is mapped to a property Atrium can write.
    pub fn writes_project(&self) -> bool {
        self.project.as_ref().is_some_and(|b| b.writable().is_ok())
    }

    pub fn container(&self) -> &ContainerRef {
        &self.container
    }

    /// Whether tasks here have a status Atrium writes (`status` is mapped
    /// and writable): then a new task must be given one.
    pub fn writes_status(&self) -> bool {
        self.status.as_ref().is_some_and(|b| b.writable().is_ok())
    }

    /// Whether tasks here can be given a size (`size` is mapped and
    /// writable).
    pub fn writes_size(&self) -> bool {
        self.size.as_ref().is_some_and(|b| b.writable().is_ok())
    }

    /// Whether tasks here can be given a parent (`parent` is mapped and
    /// writable).
    pub fn writes_parent(&self) -> bool {
        self.parent.as_ref().is_some_and(|b| b.writable().is_ok())
    }

    /// Whether subtasks can be set or reordered (`subtasks` is mapped and
    /// writable).
    pub fn writes_subtasks(&self) -> bool {
        self.subtasks.as_ref().is_some_and(|b| b.writable().is_ok())
    }

    /// Whether tasks here can be blocked by others: both sides of the
    /// dependency relation are mapped, and `blocked_by` is writable.
    pub fn writes_dependencies(&self) -> bool {
        self.blocking.is_some()
            && self
                .blocked_by
                .as_ref()
                .is_some_and(|b| b.writable().is_ok())
    }

    fn account(&self) -> &str {
        &self.container.account
    }

    /// Server-side filter for "due on or before `date`", when due is a date property.
    pub fn due_on_or_before_filter(&self, date: NaiveDate) -> Option<Value> {
        let due = self.due.as_ref()?;
        matches!(due.schema.kind, PropertyKind::Date).then(
            || json!({ "property": due.name(), "date": { "on_or_before": date.to_string() } }),
        )
    }

    // ---- read ----

    pub fn to_task(&self, page: &Page, dir: &Directory) -> Result<Task> {
        let mut extra = Map::new();
        let get = |b| bound_value(b, page);
        // Keeps the original payload of a mapped value whenever the
        // canonical field does not capture all of it, so nothing is lost.
        let mut keep = |b: &Bound, v: &PropertyValue| {
            if !is_empty(v) {
                let raw = page
                    .raw_properties
                    .get(b.name())
                    .cloned()
                    .unwrap_or_else(|| v.simplify());
                extra.insert(b.name().to_owned(), raw);
            }
        };

        let title = match get(&self.title) {
            Some((b, v)) => {
                if v.is_lossy() {
                    keep(b, v);
                }
                match v {
                    PropertyValue::Formula(FormulaValue::String(s)) => {
                        s.clone().unwrap_or_default()
                    }
                    other => match other.simplify() {
                        Value::String(s) => s,
                        _ => String::new(),
                    },
                }
            }
            None => page.title(),
        };

        let status = get(&self.status).and_then(|(b, v)| {
            let r = self.read_status(b, v);
            if r.is_none() || multi_valued(v) || v.is_lossy() {
                keep(b, v);
            }
            r
        });
        let status_option = get(&self.status)
            .filter(|(_, v)| !matches!(v, PropertyValue::Checkbox(_)))
            .and_then(|(_, v)| option_names(v).into_iter().next());
        let priority = get(&self.priority).and_then(|(b, v)| {
            let r = option_names(v).into_iter().find_map(|n| {
                if b.mapping.values.is_empty() {
                    infer_priority(&n)
                } else {
                    b.mapping.values.get(&n).and_then(|c| canonical(c))
                }
            });
            if r.is_none() || multi_valued(v) || v.is_lossy() {
                keep(b, v);
            }
            r
        });
        let due = get(&self.due).and_then(|(b, v)| {
            let r = read_date(v);
            // A time, an end or a time zone does not fit a due date.
            if r.is_none() || date_has_detail(v) || v.is_lossy() {
                keep(b, v);
            }
            r
        });
        let project = match get(&self.project) {
            Some((b, v)) if !is_empty(v) => {
                let r = self.read_project(b, v, dir);
                if r.is_none() || multi_valued(v) || v.is_lossy() {
                    keep(b, v);
                }
                // A value that does not resolve stays unresolved; it does not
                // fall back to the container's project.
                r
            }
            _ => dir
                .sole_project_for_container(&self.container)
                .map(|p| p.id.clone()),
        };
        let assignees = get(&self.assignee)
            .map(|(b, v)| {
                let (ids, unresolved) = self.read_people(b, v, dir);
                if unresolved || v.is_lossy() {
                    keep(b, v);
                }
                ids
            })
            .unwrap_or_default();

        let size = get(&self.size).and_then(|(b, v)| {
            let r = option_names(v).into_iter().find_map(|n| {
                if b.mapping.values.is_empty() {
                    infer_size(&n)
                } else {
                    b.mapping.values.get(&n).and_then(|c| canonical(c))
                }
            });
            if r.is_none() || multi_valued(v) || v.is_lossy() {
                keep(b, v);
            }
            r
        });
        let parent = get(&self.parent).and_then(|(b, v)| {
            let ids = relation_ids(v);
            if ids.len() > 1 {
                keep(b, v);
            }
            ids.into_iter().next()
        });
        let subtasks = get(&self.subtasks)
            .map(|(_, v)| relation_ids(v))
            .unwrap_or_default();
        let blocked_by = get(&self.blocked_by)
            .map(|(_, v)| relation_ids(v))
            .unwrap_or_default();
        let blocking = get(&self.blocking)
            .map(|(_, v)| relation_ids(v))
            .unwrap_or_default();

        let properties = page
            .properties
            .iter()
            .filter(|(name, _)| self.mapped_field(name).is_none() && !self.hidden.contains(name))
            .map(|(name, v)| (name.clone(), props::read(self.account(), v, dir)))
            .collect();

        for name in &self.passthrough {
            // A mapped property may already have its original payload here.
            if extra.contains_key(name) {
                continue;
            }
            if let Some(v) = page.properties.get(name) {
                let value = match page.raw_properties.get(name) {
                    Some(raw) if v.is_lossy() => raw.clone(),
                    _ => v.simplify(),
                };
                extra.insert(name.clone(), value);
            }
        }

        Ok(Task {
            source: SourceRef {
                container: self.container.clone(),
                external_id: normalize_id(&page.id),
            },
            title,
            status,
            status_option,
            priority,
            due,
            project,
            assignees,
            size,
            parent,
            subtasks,
            blocked_by,
            blocking,
            url: page.url.clone(),
            updated_at: page.last_edited_time,
            created_at: Some(page.created_time),
            extra,
            properties,
        })
    }

    fn read_status(&self, b: &Bound, v: &PropertyValue) -> Option<TaskStatus> {
        if let PropertyValue::Checkbox(checked) = v {
            let key = if *checked { "true" } else { "false" };
            return match b.mapping.values.get(key) {
                Some(c) => canonical(c),
                None if *checked => Some(TaskStatus::Done),
                None => Some(TaskStatus::Todo),
            };
        }
        option_names(v).into_iter().find_map(|n| {
            if b.mapping.values.is_empty() {
                infer_status(&n, b.status_group(&n))
            } else {
                b.mapping.values.get(&n).and_then(|c| canonical(c))
            }
        })
    }

    fn read_project(&self, b: &Bound, v: &PropertyValue, dir: &Directory) -> Option<ProjectId> {
        read_project(self.account(), b, v, dir)
    }

    /// Returns resolved person ids and whether any value did not resolve.
    fn read_people(&self, b: &Bound, v: &PropertyValue, dir: &Directory) -> (Vec<PersonId>, bool) {
        read_people(self.account(), b, v, dir)
    }

    // ---- write ----

    /// Properties for `POST /v1/pages` from a draft. Fields left `None` are
    /// not sent, so Notion applies its defaults; the status is the
    /// exception: a task always has one where the status is written.
    pub fn draft_properties(
        &self,
        draft: &TaskDraft,
        dir: &Directory,
    ) -> Result<Map<String, Value>> {
        if self.writes_status() && draft.status.is_none() && draft.status_option.is_none() {
            return Err(Error::Mapping(
                "a task needs a status: give status or status_option".into(),
            ));
        }
        let mut props = Map::new();
        let title = self
            .title
            .as_ref()
            .ok_or_else(|| Error::Mapping("data source has no title property".into()))?;
        props.insert(
            title.name().to_owned(),
            self.write_title(title, &draft.title)?,
        );
        self.put_either_status(
            &mut props,
            draft.status.as_ref(),
            draft.status_option.as_deref(),
        )?;
        if let Some(p) = draft.priority {
            self.put_priority(&mut props, p)?;
        }
        if let Some(d) = draft.due {
            self.put_due(&mut props, Some(d))?;
        }
        if let Some(project) = &draft.project {
            self.put_project(&mut props, project, dir)?;
        }
        if !draft.assignees.is_empty() {
            self.put_assignees(&mut props, &draft.assignees, dir)?;
        }
        if let Some(size) = draft.size {
            self.put_size(&mut props, Some(size))?;
        }
        if let Some(parent) = &draft.parent {
            self.put_relation(
                &mut props,
                &self.parent,
                "parent",
                std::slice::from_ref(parent),
            )?;
        }
        if !draft.blocked_by.is_empty() {
            self.put_relation(
                &mut props,
                &self.blocked_by,
                "blocked_by",
                &draft.blocked_by,
            )?;
        }
        if !draft.blocking.is_empty() {
            self.put_relation(&mut props, &self.blocking, "blocking", &draft.blocking)?;
        }
        self.put_properties(&mut props, &draft.properties, dir)?;
        Ok(props)
    }

    /// Properties for `PATCH /v1/pages/{id}`. Only fields set in the patch are sent.
    pub fn patch_properties(
        &self,
        patch: &TaskPatch,
        dir: &Directory,
    ) -> Result<Map<String, Value>> {
        let mut props = Map::new();
        if let Some(t) = &patch.title {
            let b = self
                .title
                .as_ref()
                .ok_or_else(|| Error::Mapping("data source has no title property".into()))?;
            props.insert(b.name().to_owned(), self.write_title(b, t)?);
        }
        self.put_either_status(
            &mut props,
            patch.status.as_ref(),
            patch.status_option.as_deref(),
        )?;
        if let Some(p) = patch.priority {
            self.put_priority(&mut props, p)?;
        }
        if let Some(d) = patch.due {
            self.put_due(&mut props, d)?;
        }
        if let Some(people) = &patch.assignees {
            self.put_assignees(&mut props, people, dir)?;
        }
        if let Some(project) = &patch.project {
            self.put_project(&mut props, project, dir)?;
        }
        if let Some(size) = patch.size {
            self.put_size(&mut props, size)?;
        }
        if let Some(parent) = &patch.parent {
            let ids: &[String] = parent.as_slice();
            self.put_relation(&mut props, &self.parent, "parent", ids)?;
        }
        if let Some(subtasks) = &patch.subtasks {
            self.put_relation(&mut props, &self.subtasks, "subtasks", subtasks)?;
        }
        if let Some(blockers) = &patch.blocked_by {
            self.put_relation(&mut props, &self.blocked_by, "blocked_by", blockers)?;
        }
        self.put_properties(&mut props, &patch.properties, dir)?;
        Ok(props)
    }

    fn put_either_status(
        &self,
        props: &mut Map<String, Value>,
        status: Option<&TaskStatus>,
        option: Option<&str>,
    ) -> Result<()> {
        match (status, option) {
            (Some(_), Some(_)) => Err(Error::Mapping(
                "give either status or status_option, not both".into(),
            )),
            (Some(s), None) => self.put_status(props, s),
            (None, Some(o)) => self.put_status_option(props, o),
            (None, None) => Ok(()),
        }
    }

    /// Sets the status field to one of its options by name.
    fn put_status_option(&self, props: &mut Map<String, Value>, name: &str) -> Result<()> {
        let b = self.required(&self.status, "status")?;
        let name = name.trim();
        let value = match &b.schema.kind {
            PropertyKind::Checkbox => {
                return Err(b.err("a checkbox has no options; give status instead"));
            }
            PropertyKind::RichText => b.encode_option(name)?,
            kind => {
                let options = kind.option_names();
                let found = options
                    .iter()
                    .find(|o| **o == name)
                    .or_else(|| options.iter().find(|o| o.eq_ignore_ascii_case(name)))
                    .ok_or_else(|| {
                        b.err(format!(
                            "{name:?} is not an option; options: {}",
                            options.join(", ")
                        ))
                    })?;
                b.encode_option(found)?
            }
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    /// Writes properties no field is mapped to, by name.
    fn put_properties(
        &self,
        props: &mut Map<String, Value>,
        values: &Map<String, Value>,
        dir: &Directory,
    ) -> Result<()> {
        for (name, value) in values {
            let p = self
                .schema
                .get(name)
                .filter(|_| !self.hidden.contains(name))
                .ok_or_else(|| {
                    Error::Mapping(format!(
                        "property {name:?} not found in data source {:?}",
                        self.schema.name
                    ))
                })?;
            if let Some(field) = self.mapped_field(name) {
                return Err(Error::Mapping(format!(
                    "property {name:?} is the task's {field}: set {field} instead"
                )));
            }
            props.insert(name.clone(), props::encode(self.account(), p, value, dir)?);
        }
        Ok(())
    }

    fn required<'a>(&self, b: &'a Option<Bound>, field: &str) -> Result<&'a Bound> {
        let b = b.as_ref().ok_or_else(|| {
            Error::Mapping(format!(
                "{field} is not mapped for data source {:?}",
                self.schema.name
            ))
        })?;
        b.writable()?;
        Ok(b)
    }

    fn write_title(&self, b: &Bound, text: &str) -> Result<Value> {
        b.writable()?;
        b.encode_option(text)
    }

    fn put_status(&self, props: &mut Map<String, Value>, s: &TaskStatus) -> Result<()> {
        let b = self.required(&self.status, "status")?;
        let canon = canonical_name(s);
        let value = if matches!(b.schema.kind, PropertyKind::Checkbox) {
            let checked = match b.source_values_for(&canon).first().map(String::as_str) {
                Some("true") => true,
                Some("false") => false,
                Some(other) => {
                    return Err(b.err(format!("checkbox value {other:?} is not true/false")));
                }
                None => matches!(s, TaskStatus::Done),
            };
            json!({ "checkbox": checked })
        } else {
            let name = self.option_for(b, &canon, |n| {
                infer_status(n, b.status_group(n)).map(|x| canonical_name(&x))
            })?;
            b.encode_option(&name)?
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    fn put_priority(&self, props: &mut Map<String, Value>, p: Priority) -> Result<()> {
        let b = self.required(&self.priority, "priority")?;
        let name = self.option_for(b, &canonical_name(&p), |n| {
            infer_priority(n).map(|x| canonical_name(&x))
        })?;
        props.insert(b.name().to_owned(), b.encode_option(&name)?);
        Ok(())
    }

    /// Sets or clears the size.
    fn put_size(&self, props: &mut Map<String, Value>, size: Option<TaskSize>) -> Result<()> {
        let b = self.required(&self.size, "size")?;
        let value = match size {
            Some(s) => {
                let name = self.option_for(b, &canonical_name(&s), |n| {
                    infer_size(n).map(|x| canonical_name(&x))
                })?;
                b.encode_option(&name)?
            }
            None => match &b.schema.kind {
                PropertyKind::Select { .. } => json!({ "select": null }),
                PropertyKind::MultiSelect { .. } => json!({ "multi_select": [] }),
                PropertyKind::RichText => json!({ "rich_text": [] }),
                _ => return Err(b.err("cannot be cleared")),
            },
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    /// Sets a sub-item or dependency relation to these pages, in this order.
    fn put_relation(
        &self,
        props: &mut Map<String, Value>,
        b: &Option<Bound>,
        field: &str,
        ids: &[String],
    ) -> Result<()> {
        let b = self.required(b, field)?;
        if ids.len() > MAX_RELATION {
            return Err(b.err(format!("at most {MAX_RELATION} pages at a time")));
        }
        let mut seen = Vec::new();
        for id in ids {
            let id = normalize_id(id);
            if !seen.contains(&id) {
                seen.push(id);
            }
        }
        let refs: Vec<Value> = seen.iter().map(|id| json!({ "id": id })).collect();
        props.insert(b.name().to_owned(), json!({ "relation": refs }));
        Ok(())
    }

    /// The source option for a canonical value: the value map if it has an
    /// entry, otherwise the first schema option that `infer` maps to it.
    fn option_for(
        &self,
        b: &Bound,
        canon: &str,
        infer: impl Fn(&str) -> Option<String>,
    ) -> Result<String> {
        if let Some(first) = b.source_values_for(canon).into_iter().next() {
            return Ok(first);
        }
        if b.mapping.values.is_empty()
            && let Some(o) = b
                .schema
                .kind
                .option_names()
                .into_iter()
                .find(|o| infer(o).as_deref() == Some(canon))
        {
            return Ok(o.to_owned());
        }
        Err(b.err(format!("no source value maps to {canon:?}")))
    }

    fn put_due(&self, props: &mut Map<String, Value>, due: Option<NaiveDate>) -> Result<()> {
        let b = self.required(&self.due, "due")?;
        if !matches!(b.schema.kind, PropertyKind::Date) {
            return Err(b.err("only date properties can be written"));
        }
        let v = match due {
            Some(d) => json!({ "date": { "start": d.to_string() } }),
            None => json!({ "date": null }),
        };
        props.insert(b.name().to_owned(), v);
        Ok(())
    }

    fn put_project(
        &self,
        props: &mut Map<String, Value>,
        project: &str,
        dir: &Directory,
    ) -> Result<()> {
        let Some(b) = self.project.as_ref() else {
            // A project's own task database implies the project.
            return match dir.sole_project_for_container(&self.container) {
                Some(p) if p.id == project => Ok(()),
                _ => Err(Error::Mapping(format!(
                    "project is not mapped for data source {:?}, and it does not belong to project {project:?}",
                    self.schema.name
                ))),
            };
        };
        let value = project_value(self.account(), b, project, dir)?;
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    fn put_assignees(
        &self,
        props: &mut Map<String, Value>,
        people: &[PersonId],
        dir: &Directory,
    ) -> Result<()> {
        let b = self.required(&self.assignee, "assignee")?;
        props.insert(
            b.name().to_owned(),
            people_value(self.account(), b, people, dir)?,
        );
        Ok(())
    }

    /// Whether the mapping has an assignee field at all. Without one (typical
    /// for a personal database) every task in the data source is the owner's.
    pub fn maps_assignee(&self) -> bool {
        self.assignee.is_some()
    }

    /// The assignee property's name, when it is a people property.
    pub fn assignee_people_property(&self) -> Option<&str> {
        self.assignee
            .as_ref()
            .filter(|b| matches!(b.schema.kind, PropertyKind::People))
            .map(Bound::name)
    }

    /// Whether a draft can assign `person` here: the assignee is mapped and
    /// writable, and for a people property the person has a Notion user in
    /// this account.
    pub fn can_assign(&self, person: &str, dir: &Directory) -> bool {
        let Ok(b) = self.required(&self.assignee, "assignee") else {
            return false;
        };
        match &b.schema.kind {
            PropertyKind::People => dir.user_for_person(self.account(), person).is_some(),
            _ => self
                .person_option(b, person, dir)
                .and_then(|n| b.encode_option(&n))
                .is_ok(),
        }
    }

    fn person_option(&self, b: &Bound, person: &str, dir: &Directory) -> Result<String> {
        person_option(b, person, dir)
    }
}

/// The project a relation or option value names.
fn read_project(account: &str, b: &Bound, v: &PropertyValue, dir: &Directory) -> Option<ProjectId> {
    if let PropertyValue::Relation { ids, .. } = v {
        return ids
            .iter()
            .find_map(|id| dir.project_for_page(account, id))
            .map(|p| p.id.clone());
    }
    option_names(v).into_iter().find_map(|n| {
        b.mapping
            .values
            .get(&n)
            .cloned()
            .or_else(|| dir.project_by_name(&n).map(|p| p.id.clone()))
    })
}

/// Resolved person ids of a people or option value, and whether any value
/// did not resolve.
fn read_people(
    account: &str,
    b: &Bound,
    v: &PropertyValue,
    dir: &Directory,
) -> (Vec<PersonId>, bool) {
    let users = match v {
        PropertyValue::People(users) => users.clone(),
        PropertyValue::CreatedBy(Some(u)) => vec![u.clone()],
        _ => Vec::new(),
    };
    if !users.is_empty() {
        let ids = users
            .iter()
            .map(|u| match dir.person_for_user(account, &u.id) {
                Some(p) => p.id.clone(),
                None => format!("{UNRESOLVED_USER_PREFIX}{}", normalize_id(&u.id)),
            })
            .collect();
        return (dedup(ids), false);
    }
    let mut unresolved = false;
    let ids = option_names(v)
        .into_iter()
        .filter_map(|n| {
            let r = b
                .mapping
                .values
                .get(&n)
                .cloned()
                .or_else(|| dir.person_by_name(&n).map(|p| p.id.clone()));
            unresolved |= r.is_none();
            r
        })
        .collect();
    (dedup(ids), unresolved)
}

/// The property value that names `project`.
fn project_value(account: &str, b: &Bound, project: &str, dir: &Directory) -> Result<Value> {
    b.writable()?;
    if matches!(b.schema.kind, PropertyKind::Relation { .. }) {
        let p = dir
            .projects
            .iter()
            .find(|p| p.id == project)
            .ok_or_else(|| b.err(format!("unknown project {project:?}")))?;
        let page = p
            .page
            .as_ref()
            .filter(|s| s.container.connector == CONNECTOR_ID && s.container.account == account)
            .ok_or_else(|| {
                b.err(format!(
                    "project {project:?} has no Notion page in account {account:?}"
                ))
            })?;
        return Ok(json!({ "relation": [{ "id": normalize_id(&page.external_id) }] }));
    }
    let name = b
        .source_values_for(project)
        .into_iter()
        .next()
        .or_else(|| {
            // The option that reads as this project (see
            // `Directory::project_by_name`): its name, an alias or its id.
            let p = dir.projects.iter().find(|p| p.id == project)?;
            let options = b.schema.kind.option_names();
            std::iter::once(&p.name)
                .chain(&p.aliases)
                .chain(std::iter::once(&p.id))
                .find_map(|n| options.iter().find(|o| o.eq_ignore_ascii_case(n)))
                .map(|o| (*o).to_owned())
        })
        .ok_or_else(|| b.err(format!("no source value for project {project:?}")))?;
    b.encode_option(&name)
}

/// The property value that names `people` (Notion users, or options).
/// An empty list clears people and multi-select properties.
fn people_value(account: &str, b: &Bound, people: &[PersonId], dir: &Directory) -> Result<Value> {
    Ok(match &b.schema.kind {
        PropertyKind::People => {
            let users = people
                .iter()
                .take(100)
                .map(|p| {
                    dir.user_for_person(account, p)
                        .map(|id| json!({ "object": "user", "id": id }))
                        .ok_or_else(|| {
                            b.err(format!(
                                "person {p:?} has no Notion identity in account {account:?}"
                            ))
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            json!({ "people": users })
        }
        PropertyKind::MultiSelect { .. } => {
            let names = people
                .iter()
                .map(|p| person_option(b, p, dir).map(|n| json!({ "name": n })))
                .collect::<Result<Vec<_>>>()?;
            json!({ "multi_select": names })
        }
        _ => {
            let first = people
                .first()
                .ok_or_else(|| b.err("needs at least one person"))?;
            b.encode_option(&person_option(b, first, dir)?)?
        }
    })
}

fn person_option(b: &Bound, person: &str, dir: &Directory) -> Result<String> {
    b.source_values_for(person)
        .into_iter()
        .next()
        .or_else(|| {
            dir.people
                .iter()
                .find(|p| p.id == person)
                .map(|p| p.name.clone())
        })
        .ok_or_else(|| b.err(format!("no source value for person {person:?}")))
}

/// More than one option or reference: a single canonical value drops the rest.
fn multi_valued(v: &PropertyValue) -> bool {
    match v {
        PropertyValue::MultiSelect(os) => os.len() > 1,
        PropertyValue::Relation { ids, .. } => ids.len() > 1,
        _ => false,
    }
}

fn date_has_detail(v: &PropertyValue) -> bool {
    match v {
        PropertyValue::Date(Some(d)) | PropertyValue::Formula(FormulaValue::Date(Some(d))) => {
            d.has_time() || d.is_range() || d.time_zone.is_some()
        }
        PropertyValue::Rollup(r) => r.get("date").is_some_and(|d| {
            d.get("end").is_some_and(|e| !e.is_null())
                || d.get("start")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.len() > 10)
        }),
        _ => false,
    }
}

fn dedup(ids: Vec<PersonId>) -> Vec<PersonId> {
    let mut out: Vec<PersonId> = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn bound_value<'a>(b: &'a Option<Bound>, page: &'a Page) -> Option<(&'a Bound, &'a PropertyValue)> {
    let b = b.as_ref()?;
    page.properties.get(b.name()).map(|v| (b, v))
}

fn read_date(v: &PropertyValue) -> Option<NaiveDate> {
    match v {
        PropertyValue::Date(Some(d)) | PropertyValue::Formula(FormulaValue::Date(Some(d))) => {
            d.start_date()
        }
        PropertyValue::Rollup(r) => {
            let d = r.get("date").filter(|d| !d.is_null())?;
            d.get("start")
                .and_then(Value::as_str)
                .and_then(crate::api::parse_date_prefix)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::fixture_schema;
    use atrium_core::model::Identity;

    const ACCOUNT: &str = "work";
    const DS: &str = "d5000000-0000-4000-8000-000000000001";
    const PROJECT_PAGE: &str = "b0000000-0000-4000-8000-00000000a001";
    const ALEX: &str = "a5000000-0000-4000-8000-000000000001";

    fn container() -> ContainerRef {
        ContainerRef {
            connector: "notion".into(),
            account: ACCOUNT.into(),
            container_id: DS.into(),
        }
    }

    fn mapping() -> Mapping {
        Mapping::from_yaml(&format!(
            r#"
source: notion:{ACCOUNT}/{DS}
fields:
  title:    {{ property: "Name" }}
  status:   {{ property: "Stage", values: {{ "Backlog": todo, "Doing": in_progress, "Blocked": blocked, "Done ✅": done, "Archived": done }} }}
  priority: {{ property: "Prio",  values: {{ "P0": urgent, "P1": high, "P2": medium, "P3": low }} }}
  due:      {{ property: "Deadline" }}
  project:  {{ property: "Project", relation: projects }}
  assignee: {{ property: "Owner", people: true }}
passthrough: ["Sprint", "Estimate", "Ticket"]
"#
        ))
        .unwrap()
    }

    fn directory() -> Directory {
        Directory {
            people: vec![Person {
                id: "alex".into(),
                name: "Alex Example".into(),
                aliases: vec!["AE".into()],
                emails: vec![],
                identities: vec![Identity {
                    connector: "notion".into(),
                    account: ACCOUNT.into(),
                    // Stored without hyphens to exercise id normalisation.
                    external_id: ALEX.replace('-', ""),
                }],
            }],
            projects: vec![Project {
                id: "apollo".into(),
                name: "Apollo".into(),
                aliases: vec!["Project Apollo".into()],
                keywords: vec![],
                page: Some(SourceRef {
                    container: ContainerRef {
                        connector: "notion".into(),
                        account: ACCOUNT.into(),
                        container_id: "workspace".into(),
                    },
                    external_id: PROJECT_PAGE.into(),
                }),
                task_containers: vec![],
                calendar_containers: vec![],
                people: vec![],
            }],
        }
    }

    fn mapper() -> TaskMapper {
        TaskMapper::new(container(), &mapping(), fixture_schema()).unwrap()
    }

    fn page() -> Page {
        serde_json::from_str(include_str!("../tests/fixtures/page_task.json")).unwrap()
    }

    fn set(page: &mut Page, name: &str, raw: Value) {
        page.set_property(name, raw);
    }

    #[test]
    fn reads_page_into_task() {
        let t = mapper().to_task(&page(), &directory()).unwrap();
        assert_eq!(t.title, "Write quarterly report");
        assert_eq!(t.status, Some(TaskStatus::InProgress));
        assert_eq!(t.priority, Some(Priority::High));
        assert_eq!(t.due, NaiveDate::from_ymd_opt(2026, 11, 20));
        assert_eq!(t.project.as_deref(), Some("apollo"));
        assert_eq!(
            t.assignees,
            ["alex", "notion-user:a5000000-0000-4000-8000-000000000099"]
        );
        assert_eq!(t.source.external_id, "c0000000-0000-4000-8000-000000000001");
        assert_eq!(t.source.container, container());
        assert_eq!(t.updated_at.to_rfc3339(), "2026-11-05T10:30:00+00:00");
        assert_eq!(
            Value::Object(t.extra),
            json!({ "Sprint": "Sprint 7", "Estimate": 3.0, "Ticket": "TSK-42" })
        );
    }

    #[test]
    fn unmapped_values_land_in_extra() {
        let mut p = page();
        set(
            &mut p,
            "Stage",
            json!({ "type": "status", "status": { "name": "Triage" } }),
        );
        set(
            &mut p,
            "Project",
            json!({ "type": "relation", "relation": [{ "id": "unknown" }] }),
        );
        let t = mapper().to_task(&p, &directory()).unwrap();
        assert_eq!(t.status, None);
        assert_eq!(t.project, None);
        // The original payloads, exactly as Notion sent them.
        assert_eq!(
            t.extra["Stage"],
            json!({ "type": "status", "status": { "name": "Triage" } })
        );
        assert_eq!(
            t.extra["Project"],
            json!({ "type": "relation", "relation": [{ "id": "unknown" }] })
        );
    }

    fn two_projects_sharing(c: ContainerRef) -> Directory {
        let mut dir = directory();
        let mut other = dir.projects[0].clone();
        other.id = "zeus".into();
        other.page = None;
        dir.projects[0].task_containers.push(c.clone());
        other.task_containers.push(c);
        dir.projects.push(other);
        dir
    }

    #[test]
    fn shared_container_implies_no_project() {
        let mut p = page();
        set(
            &mut p,
            "Project",
            json!({ "type": "relation", "relation": [] }),
        );
        let t = mapper()
            .to_task(&p, &two_projects_sharing(container()))
            .unwrap();
        assert_eq!(t.project, None);

        // Unmapped project field, shared container: writing a project fails
        // instead of silently picking one.
        let mut m = mapping();
        m.fields.project = None;
        let unmapped = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let draft = TaskDraft {
            title: "x".into(),
            project: Some("apollo".into()),
            ..TaskDraft::default()
        };
        assert!(
            unmapped
                .draft_properties(&draft, &two_projects_sharing(container()))
                .is_err()
        );
    }

    #[test]
    fn unresolved_relation_does_not_fall_back_to_container() {
        let mut dir = directory();
        dir.projects[0].task_containers.push(container());
        let mut p = page();
        set(
            &mut p,
            "Project",
            json!({ "type": "relation", "relation": [{ "id": "b0000000-0000-4000-8000-00000000ffff" }] }),
        );
        let t = mapper().to_task(&p, &dir).unwrap();
        assert_eq!(t.project, None);
        assert!(t.extra.contains_key("Project"));
    }

    #[test]
    fn timed_and_ranged_due_dates_keep_the_original() {
        let m = mapper();
        let dir = directory();
        for date in [
            json!({ "start": "2026-11-20T09:30:00.000+01:00", "end": null, "time_zone": null }),
            json!({ "start": "2026-11-20", "end": "2026-11-22", "time_zone": null }),
            json!({ "start": "2026-11-20T09:30:00.000", "end": null, "time_zone": "Europe/Amsterdam" }),
        ] {
            let raw = json!({ "id": "dl%3A1", "type": "date", "date": date });
            let mut p = page();
            set(&mut p, "Deadline", raw.clone());
            let t = m.to_task(&p, &dir).unwrap();
            assert_eq!(t.due, NaiveDate::from_ymd_opt(2026, 11, 20));
            assert_eq!(t.extra["Deadline"], raw);
        }
        // A plain date is fully captured by `due`.
        let t = m.to_task(&page(), &dir).unwrap();
        assert!(!t.extra.contains_key("Deadline"));
    }

    #[test]
    fn multi_values_keep_the_original() {
        let ds: crate::api::DataSource = serde_json::from_value(json!({
            "id": "ds-tags", "parent": { "type": "database_id", "database_id": "db-tags" },
            "title": [{ "plain_text": "Tags" }],
            "properties": {
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Tags": { "id": "t", "name": "Tags", "type": "multi_select",
                    "multi_select": { "options": [{ "name": "P1" }, { "name": "Weird" }] } },
                "Project": { "id": "r", "name": "Project", "type": "relation", "relation": {} }
            }
        }))
        .unwrap();
        let m = Mapping::from_yaml(
            r#"
source: notion:work/ds-tags
fields:
  priority: { property: "Tags", values: { "P1": high } }
  project:  { property: "Project", relation: projects }
"#,
        )
        .unwrap();
        let mapper = TaskMapper::new(container(), &m, Schema::from_data_source(&ds)).unwrap();
        let tags = json!({ "type": "multi_select", "multi_select": [{ "name": "P1" }, { "name": "Weird" }] });
        let relation = json!({ "type": "relation", "relation": [
            { "id": PROJECT_PAGE }, { "id": "b0000000-0000-4000-8000-00000000ffff" }
        ] });
        let page: Page = serde_json::from_value(json!({
            "id": "p1", "created_time": "2026-11-01T00:00:00Z", "last_edited_time": "2026-11-02T00:00:00Z",
            "parent": { "type": "data_source_id", "data_source_id": "ds-tags" },
            "properties": {
                "Name": { "type": "title", "title": [{ "plain_text": "Mixed" }] },
                "Tags": tags, "Project": relation
            }
        }))
        .unwrap();
        let t = mapper.to_task(&page, &directory()).unwrap();
        assert_eq!(t.priority, Some(Priority::High));
        assert_eq!(t.project.as_deref(), Some("apollo"));
        assert_eq!(t.extra["Tags"], tags);
        assert_eq!(t.extra["Project"], relation);
    }

    /// E: a property that is both mapped and passed through keeps the
    /// original payload preserved by the mapped field.
    #[test]
    fn mapped_and_passthrough_property_keeps_the_original() {
        let mut m = mapping();
        m.passthrough.push("Stage".into());
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let triage = json!({ "id": "st%3A1", "type": "status", "status": { "name": "Triage" } });
        let mut p = page();
        set(&mut p, "Stage", triage.clone());
        let t = mapper.to_task(&p, &directory()).unwrap();
        assert_eq!(t.status, None);
        assert_eq!(t.extra["Stage"], triage);

        // Resolved and lossless: the compact passthrough value as before.
        let t = mapper.to_task(&page(), &directory()).unwrap();
        assert_eq!(t.extra["Stage"], json!("Doing"));
    }

    /// E: values read from rich text keep their raw payload when it has
    /// links or mentions, even though they resolved.
    #[test]
    fn resolved_rich_text_values_keep_links_and_mentions() {
        let ds: crate::api::DataSource = serde_json::from_value(json!({
            "id": "ds-text", "parent": { "type": "database_id", "database_id": "db-text" },
            "title": [{ "plain_text": "Text" }],
            "properties": {
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "State": { "id": "s", "name": "State", "type": "rich_text", "rich_text": {} },
                "Who": { "id": "w", "name": "Who", "type": "rich_text", "rich_text": {} }
            }
        }))
        .unwrap();
        let m = Mapping::from_yaml(
            r#"
source: notion:work/ds-text
fields:
  status:   { property: "State", values: { "Done": done } }
  assignee: { property: "Who" }
passthrough: ["State"]
"#,
        )
        .unwrap();
        let mapper = TaskMapper::new(container(), &m, Schema::from_data_source(&ds)).unwrap();
        let state = json!({ "type": "rich_text", "rich_text": [
            { "type": "text", "plain_text": "Done", "href": "https://example.com/pr/1" }
        ] });
        let who = json!({ "type": "rich_text", "rich_text": [
            { "type": "mention", "plain_text": "Alex Example", "href": null }
        ] });
        let page: Page = serde_json::from_value(json!({
            "id": "p1", "created_time": "2026-11-01T00:00:00Z", "last_edited_time": "2026-11-02T00:00:00Z",
            "parent": { "type": "data_source_id", "data_source_id": "ds-text" },
            "properties": {
                "Name": { "type": "title", "title": [{ "plain_text": "Linked" }] },
                "State": state, "Who": who
            }
        }))
        .unwrap();
        let t = mapper.to_task(&page, &directory()).unwrap();
        assert_eq!(t.status, Some(TaskStatus::Done));
        assert_eq!(t.assignees, ["alex"]);
        assert_eq!(t.extra["State"], state);
        assert_eq!(t.extra["Who"], who);
    }

    #[test]
    fn lossy_passthrough_keeps_the_original() {
        let mut m = mapping();
        m.passthrough = vec!["Notes".into(), "Files".into(), "Plain".into()];
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let notes = json!({ "type": "rich_text", "rich_text": [
            { "type": "text", "plain_text": "see ", "href": null },
            { "type": "text", "plain_text": "spec", "href": "https://example.com/spec" }
        ] });
        let files = json!({ "type": "files", "files": [
            { "name": "plan.pdf", "type": "external", "external": { "url": "https://example.com/plan.pdf" } }
        ] });
        let mut p = page();
        set(&mut p, "Notes", notes.clone());
        set(&mut p, "Files", files.clone());
        set(
            &mut p,
            "Plain",
            json!({ "type": "rich_text", "rich_text": [{ "type": "text", "plain_text": "just text" }] }),
        );
        let t = mapper.to_task(&p, &directory()).unwrap();
        assert_eq!(t.extra["Notes"], notes);
        assert_eq!(t.extra["Files"], files);
        assert_eq!(t.extra["Plain"], json!("just text"));
    }

    #[test]
    fn empty_values_read_as_none_without_extra() {
        let mut p = page();
        set(&mut p, "Stage", json!({ "type": "status", "status": null }));
        set(&mut p, "Deadline", json!({ "type": "date", "date": null }));
        set(&mut p, "Owner", json!({ "type": "people", "people": [] }));
        let t = mapper().to_task(&p, &directory()).unwrap();
        assert_eq!((t.status, t.due), (None, None));
        assert!(t.assignees.is_empty());
        assert!(!t.extra.contains_key("Stage") && !t.extra.contains_key("Deadline"));
    }

    #[test]
    fn container_implies_project_when_relation_is_empty() {
        let mut dir = directory();
        dir.projects[0].task_containers.push(container());
        let mut p = page();
        set(
            &mut p,
            "Project",
            json!({ "type": "relation", "relation": [] }),
        );
        let t = mapper().to_task(&p, &dir).unwrap();
        assert_eq!(t.project.as_deref(), Some("apollo"));
    }

    #[test]
    fn writes_draft_properties() {
        let draft = TaskDraft {
            title: "Call the venue".into(),
            target: Some(container()),
            status: Some(TaskStatus::Done),
            priority: Some(Priority::Urgent),
            due: NaiveDate::from_ymd_opt(2026, 12, 1),
            project: Some("apollo".into()),
            assignees: vec![
                "alex".into(),
                "notion-user:a5000000000040008000000000000099".into(),
            ],
            ..TaskDraft::default()
        };
        let props = mapper().draft_properties(&draft, &directory()).unwrap();
        assert_eq!(
            Value::Object(props),
            json!({
                "Name": { "title": [{ "type": "text", "text": { "content": "Call the venue" } }] },
                // "Done ✅" comes before "Archived" in the schema, so it wins.
                "Stage": { "status": { "name": "Done ✅" } },
                "Prio": { "select": { "name": "P0" } },
                "Deadline": { "date": { "start": "2026-12-01" } },
                "Project": { "relation": [{ "id": PROJECT_PAGE }] },
                "Owner": { "people": [
                    { "object": "user", "id": ALEX },
                    { "object": "user", "id": "a5000000-0000-4000-8000-000000000099" }
                ] }
            })
        );
    }

    #[test]
    fn minimal_draft_only_sets_title_and_status() {
        let draft = TaskDraft {
            title: "Just a title".into(),
            status: Some(TaskStatus::Todo),
            ..TaskDraft::default()
        };
        let props = mapper().draft_properties(&draft, &directory()).unwrap();
        assert_eq!(props.keys().collect::<Vec<_>>(), ["Name", "Stage"]);
    }

    #[test]
    fn a_draft_without_a_status_is_refused() {
        let draft = TaskDraft {
            title: "Just a title".into(),
            ..TaskDraft::default()
        };
        let err = mapper().draft_properties(&draft, &directory()).unwrap_err();
        assert!(err.to_string().contains("needs a status"), "{err}");
    }

    #[test]
    fn writes_patch_properties_and_clears_due() {
        let patch = TaskPatch {
            status: Some(TaskStatus::Blocked),
            due: Some(None),
            ..TaskPatch::default()
        };
        let props = mapper().patch_properties(&patch, &directory()).unwrap();
        assert_eq!(
            Value::Object(props),
            json!({ "Stage": { "status": { "name": "Blocked" } }, "Deadline": { "date": null } })
        );
    }

    #[test]
    fn patch_replaces_or_clears_assignees() {
        let m = mapper();
        let set = TaskPatch {
            assignees: Some(vec!["alex".into()]),
            ..TaskPatch::default()
        };
        let props = m.patch_properties(&set, &directory()).unwrap();
        assert_eq!(
            Value::Object(props),
            json!({ "Owner": { "people": [{ "object": "user", "id": ALEX }] } })
        );
        let clear = TaskPatch {
            assignees: Some(vec![]),
            ..TaskPatch::default()
        };
        let props = m.patch_properties(&clear, &directory()).unwrap();
        assert_eq!(Value::Object(props), json!({ "Owner": { "people": [] } }));
    }

    #[test]
    fn value_maps_round_trip() {
        let m = mapper();
        let dir = directory();
        for status in [
            TaskStatus::Todo,
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            TaskStatus::Done,
        ] {
            let props = m
                .patch_properties(
                    &TaskPatch {
                        status: Some(status.clone()),
                        ..TaskPatch::default()
                    },
                    &directory(),
                )
                .unwrap();
            let mut p = page();
            p.properties.insert(
                "Stage".into(),
                PropertyValue::parse(
                    &json!({ "type": "status", "status": props["Stage"]["status"] }),
                ),
            );
            assert_eq!(m.to_task(&p, &dir).unwrap().status, Some(status));
        }
        for prio in [
            Priority::Urgent,
            Priority::High,
            Priority::Medium,
            Priority::Low,
        ] {
            let props = m
                .patch_properties(
                    &TaskPatch {
                        priority: Some(prio),
                        ..TaskPatch::default()
                    },
                    &directory(),
                )
                .unwrap();
            let mut p = page();
            p.properties.insert(
                "Prio".into(),
                PropertyValue::parse(
                    &json!({ "type": "select", "select": props["Prio"]["select"] }),
                ),
            );
            assert_eq!(m.to_task(&p, &dir).unwrap().priority, Some(prio));
        }
    }

    #[test]
    fn errors_on_unmapped_canonical_value() {
        let err = mapper()
            .patch_properties(
                &TaskPatch {
                    status: Some(TaskStatus::Cancelled),
                    ..TaskPatch::default()
                },
                &directory(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::Mapping(m) if m.contains("cancelled")));
    }

    #[test]
    fn errors_on_unknown_person_and_project() {
        let m = mapper();
        let dir = directory();
        let draft = TaskDraft {
            title: "x".into(),
            assignees: vec!["nobody".into()],
            ..TaskDraft::default()
        };
        assert!(m.draft_properties(&draft, &dir).is_err());
        let draft = TaskDraft {
            title: "x".into(),
            project: Some("nope".into()),
            ..TaskDraft::default()
        };
        assert!(m.draft_properties(&draft, &dir).is_err());
    }

    #[test]
    fn can_assign_needs_a_user_in_the_account() {
        let mut dir = directory();
        let mut guest = dir.people[0].clone();
        guest.id = "guest".into();
        guest.identities[0].account = "personal".into();
        dir.people.push(guest);
        let m = mapper();
        assert!(m.can_assign("alex", &dir));
        assert!(!m.can_assign("guest", &dir));
        assert!(!m.can_assign("nobody", &dir));
        assert_eq!(m.assignee_people_property(), Some("Owner"));
        assert!(m.maps_assignee());

        let mut unmapped = mapping();
        unmapped.fields.assignee = None;
        let m = TaskMapper::new(container(), &unmapped, fixture_schema()).unwrap();
        assert!(!m.can_assign("alex", &dir));
        assert_eq!(m.assignee_people_property(), None);
        assert!(!m.maps_assignee());
    }

    #[test]
    fn rejects_bad_mappings() {
        let mut m = mapping();
        m.fields.due.as_mut().unwrap().property = "Missing".into();
        assert!(TaskMapper::new(container(), &m, fixture_schema()).is_err());

        let mut m = mapping();
        m.fields.due.as_mut().unwrap().property = "Owner".into();
        let err = TaskMapper::new(container(), &m, fixture_schema()).unwrap_err();
        assert!(err.to_string().contains("type people"));

        let mut m = mapping();
        m.fields
            .priority
            .as_mut()
            .unwrap()
            .values
            .insert("P1".into(), "very-high".into());
        assert!(TaskMapper::new(container(), &m, fixture_schema()).is_err());
    }

    #[test]
    fn warns_on_unknown_options_and_passthrough() {
        let mut m = mapping();
        m.fields
            .status
            .as_mut()
            .unwrap()
            .values
            .insert("Gone".into(), "done".into());
        m.passthrough.push("Nope".into());
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        assert_eq!(mapper.warnings().len(), 2);
    }

    #[test]
    fn read_only_properties_cannot_be_written() {
        let mut m = mapping();
        m.fields.status = Some(FieldMapping {
            property: "Late".into(),
            values: [("yes".to_owned(), "done".to_owned())].into(),
            relation: None,
            people: false,
        });
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let err = mapper
            .patch_properties(
                &TaskPatch {
                    status: Some(TaskStatus::Done),
                    ..TaskPatch::default()
                },
                &directory(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("read-only"));
    }

    #[test]
    fn infers_values_without_value_maps() {
        let mut m = mapping();
        m.fields.status.as_mut().unwrap().values.clear();
        m.fields.priority.as_mut().unwrap().values.clear();
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let mut p = page();
        set(
            &mut p,
            "Stage",
            json!({ "type": "status", "status": { "id": "o5", "name": "Archived" } }),
        );
        set(
            &mut p,
            "Prio",
            json!({ "type": "select", "select": { "name": "P3" } }),
        );
        let t = mapper.to_task(&p, &directory()).unwrap();
        // "Archived" has no keyword; its status group "Complete" decides.
        assert_eq!(t.status, Some(TaskStatus::Done));
        assert_eq!(t.priority, Some(Priority::Low));
        let props = mapper
            .patch_properties(
                &TaskPatch {
                    status: Some(TaskStatus::Todo),
                    ..TaskPatch::default()
                },
                &directory(),
            )
            .unwrap();
        assert_eq!(props["Stage"], json!({ "status": { "name": "Backlog" } }));
    }

    #[test]
    fn checkbox_status_and_select_project_and_people() {
        // A personal-style database: Done checkbox, Area select, Who multi-select.
        let schema: crate::api::DataSource = serde_json::from_value(json!({
            "id": "ds-personal", "parent": { "type": "database_id", "database_id": "db-personal" },
            "title": [{ "plain_text": "Todo" }],
            "properties": {
                "Task": { "id": "title", "name": "Task", "type": "title", "title": {} },
                "Done": { "id": "a", "name": "Done", "type": "checkbox", "checkbox": {} },
                "Area": { "id": "b", "name": "Area", "type": "select", "select": { "options": [{ "name": "Apollo" }, { "name": "Home" }] } },
                "Who": { "id": "c", "name": "Who", "type": "multi_select", "multi_select": { "options": [{ "name": "AE" }, { "name": "Me" }] } }
            }
        }))
        .unwrap();
        let schema = Schema::from_data_source(&schema);
        let m = Mapping::from_yaml(
            r#"
source: notion:work/ds-personal
fields:
  status:   { property: "Done" }
  project:  { property: "Area", values: { "Home": home } }
  assignee: { property: "Who", values: { "Me": alex } }
"#,
        )
        .unwrap();
        let mapper = TaskMapper::new(container(), &m, schema).unwrap();
        let page: Page = serde_json::from_value(json!({
            "id": "p1", "created_time": "2026-11-01T00:00:00Z", "last_edited_time": "2026-11-02T00:00:00Z",
            "parent": { "type": "data_source_id", "data_source_id": "ds-personal" },
            "properties": {
                "Task": { "type": "title", "title": [{ "plain_text": "Fix sink" }] },
                "Done": { "type": "checkbox", "checkbox": true },
                "Area": { "type": "select", "select": { "name": "Apollo" } },
                "Who": { "type": "multi_select", "multi_select": [{ "name": "Me" }, { "name": "AE" }] }
            }
        }))
        .unwrap();
        let dir = directory();
        let t = mapper.to_task(&page, &dir).unwrap();
        assert_eq!(t.title, "Fix sink");
        assert_eq!(t.status, Some(TaskStatus::Done));
        // Not in the value map, so matched by project name.
        assert_eq!(t.project.as_deref(), Some("apollo"));
        // "Me" via the value map, "AE" via the person's alias.
        assert_eq!(t.assignees, ["alex"]);

        let draft = TaskDraft {
            title: "Buy paint".into(),
            status: Some(TaskStatus::Todo),
            project: Some("apollo".into()),
            assignees: vec!["alex".into()],
            ..TaskDraft::default()
        };
        let props = mapper.draft_properties(&draft, &dir).unwrap();
        assert_eq!(props["Done"], json!({ "checkbox": false }));
        assert_eq!(props["Area"], json!({ "select": { "name": "Apollo" } }));
        assert_eq!(props["Who"], json!({ "multi_select": [{ "name": "Me" }] }));
    }

    #[test]
    fn due_filter_uses_date_property() {
        let f = mapper().due_on_or_before_filter(NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        assert_eq!(
            f,
            Some(json!({ "property": "Deadline", "date": { "on_or_before": "2026-11-30" } }))
        );
    }

    #[test]
    fn infers_common_names() {
        assert_eq!(infer_status("Not started", None), Some(TaskStatus::Todo));
        assert_eq!(
            infer_status("In review", None),
            Some(TaskStatus::InProgress)
        );
        assert_eq!(infer_status("Won't do", None), Some(TaskStatus::Cancelled));
        assert_eq!(
            infer_status("Waiting on client", None),
            Some(TaskStatus::Blocked)
        );
        assert_eq!(
            infer_status("Zzz", Some("Complete")),
            Some(TaskStatus::Done)
        );
        assert_eq!(infer_priority("🔥 Highest"), Some(Priority::Urgent));
        assert_eq!(infer_priority("High"), Some(Priority::High));
        assert_eq!(infer_priority("🔥High"), Some(Priority::High));
        assert_eq!(infer_priority("🔥"), Some(Priority::Urgent));
        assert_eq!(infer_priority("Normal"), Some(Priority::Medium));
        assert_eq!(infer_priority("p3"), Some(Priority::Low));
        assert_eq!(infer_priority("Sprint 7"), None);
    }

    fn hidden_mapper() -> TaskMapper {
        let mut m = mapper();
        m.hide(["atrium_id".to_owned()]);
        m
    }

    #[test]
    fn reads_status_option_and_other_properties() {
        let t = hidden_mapper().to_task(&page(), &directory()).unwrap();
        assert_eq!(t.status_option.as_deref(), Some("Doing"));
        // Mapped and hidden properties are left out.
        let mut names: Vec<&str> = t.properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["Created", "Estimate", "Late", "Sprint", "Ticket"]);
        assert_eq!(t.properties["Sprint"], json!("Sprint 7"));
        assert_eq!(t.properties["Estimate"], json!(3.0));
    }

    #[test]
    fn people_properties_read_as_person_ids() {
        let schema = fixture_schema();
        let m = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  title: {{ property: \"Name\" }}\n"
        ))
        .unwrap();
        let m = TaskMapper::new(container(), &m, schema).unwrap();
        let t = m.to_task(&page(), &directory()).unwrap();
        assert_eq!(
            t.properties["Owner"],
            json!(["alex", "notion-user:a5000000-0000-4000-8000-000000000099"])
        );
        assert_eq!(t.properties["Project"], json!([PROJECT_PAGE]));
        // And they write back as they read.
        let patch = TaskPatch {
            properties: [("Owner".to_owned(), t.properties["Owner"].clone())]
                .into_iter()
                .collect(),
            ..TaskPatch::default()
        };
        let props = m.patch_properties(&patch, &directory()).unwrap();
        assert_eq!(
            props["Owner"],
            json!({ "people": [
                { "object": "user", "id": ALEX },
                { "object": "user", "id": "a5000000-0000-4000-8000-000000000099" }
            ] })
        );
    }

    #[test]
    fn lists_statuses_with_meaning_and_group() {
        let statuses = mapper().statuses();
        let names: Vec<&str> = statuses.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["Backlog", "Doing", "Blocked", "Done ✅", "Archived"]
        );
        assert_eq!(statuses[2].status, Some(TaskStatus::Blocked));
        assert_eq!(statuses[2].group.as_deref(), Some("In progress"));
        assert_eq!(statuses[4].status, Some(TaskStatus::Done));
        assert_eq!(statuses[0].color, None);
        assert_eq!(statuses[1].color.as_deref(), Some("blue"));
    }

    #[test]
    fn describes_properties() {
        let info = hidden_mapper().properties_info();
        let get = |n: &str| info.iter().find(|p| p.name == n).unwrap();
        assert!(info.iter().all(|p| p.name != "atrium_id"));
        assert_eq!(get("Stage").field.as_deref(), Some("status"));
        assert!(!get("Stage").writable);
        assert_eq!(get("Stage").options.len(), 5);
        assert!(get("Sprint").writable);
        assert_eq!(get("Sprint").kind, "select");
        assert_eq!(get("Sprint").options[0].name, "Sprint 7");
        assert!(!get("Late").writable);
        assert!(!get("Ticket").writable);
    }

    #[test]
    fn marks_pinned_properties() {
        let mut m = mapping();
        m.pinned = vec!["Sprint".into(), "Gone".into()];
        let mapper = TaskMapper::new(container(), &m, fixture_schema()).unwrap();
        let info = mapper.properties_info();
        let pinned: Vec<&str> = info
            .iter()
            .filter(|p| p.pinned)
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(pinned, ["Sprint"]);
        assert!(
            mapper
                .warnings()
                .contains(&"pinned: property \"Gone\" not found".to_owned())
        );
    }

    #[test]
    fn writes_status_options_by_name() {
        let m = mapper();
        let patch = TaskPatch {
            status_option: Some("archived".into()),
            ..TaskPatch::default()
        };
        let props = m.patch_properties(&patch, &directory()).unwrap();
        assert_eq!(props["Stage"], json!({ "status": { "name": "Archived" } }));
        let bad = TaskPatch {
            status_option: Some("Shipped".into()),
            ..TaskPatch::default()
        };
        let e = m.patch_properties(&bad, &directory()).unwrap_err();
        assert!(e.to_string().contains("Backlog, Doing"), "{e}");
        let both = TaskPatch {
            status: Some(TaskStatus::Done),
            status_option: Some("Archived".into()),
            ..TaskPatch::default()
        };
        assert!(m.patch_properties(&both, &directory()).is_err());
        let draft = TaskDraft {
            title: "x".into(),
            status_option: Some("Blocked".into()),
            ..TaskDraft::default()
        };
        let props = m.draft_properties(&draft, &directory()).unwrap();
        assert_eq!(props["Stage"], json!({ "status": { "name": "Blocked" } }));
    }

    #[test]
    fn writes_other_properties_by_name() {
        let m = hidden_mapper();
        let set = |pairs: Value| TaskPatch {
            properties: pairs.as_object().unwrap().clone(),
            ..TaskPatch::default()
        };
        let props = m
            .patch_properties(
                &set(json!({ "Sprint": "sprint 7", "Estimate": 5 })),
                &directory(),
            )
            .unwrap();
        assert_eq!(props["Sprint"], json!({ "select": { "name": "Sprint 7" } }));
        assert_eq!(props["Estimate"], json!({ "number": 5 }));
        let cleared = m
            .patch_properties(
                &set(json!({ "Sprint": null, "Estimate": null })),
                &directory(),
            )
            .unwrap();
        assert_eq!(cleared["Sprint"], json!({ "select": null }));
        assert_eq!(cleared["Estimate"], json!({ "number": null }));
        for (bad, why) in [
            (json!({ "Sprint": "Sprint 99" }), "not an option"),
            (json!({ "Estimate": "lots" }), "not a number"),
            (json!({ "Late": true }), "cannot be written"),
            (json!({ "Stage": "Doing" }), "set status instead"),
            (json!({ "atrium_id": "x" }), "not found"),
            (json!({ "Nope": 1 }), "not found"),
        ] {
            let e = m
                .patch_properties(&set(bad.clone()), &directory())
                .unwrap_err();
            assert!(e.to_string().contains(why), "{bad}: {e}");
        }
    }

    /// The fixture database with a Size select and its own sub-item
    /// relation, both sides.
    fn sized_mapper(extra: &str) -> TaskMapper {
        let mut ds: Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        let rel = |id: &str| {
            json!({ "id": id, "type": "relation", "relation": {
                "database_id": "db000000-0000-4000-8000-000000000001", "data_source_id": DS,
                "type": "dual_property", "dual_property": {} } })
        };
        let props = ds["properties"].as_object_mut().unwrap();
        props.insert(
            "Size".into(),
            json!({ "id": "sz", "type": "select", "select": { "options": [
            { "name": "⚡ Quick" }, { "name": "Session" }, { "name": "Feature" } ] } }),
        );
        props.insert("Parent item".into(), rel("pa"));
        props.insert("Sub-items".into(), rel("su"));
        let schema = Schema::from_data_source(&serde_json::from_value(ds).unwrap());
        let mut m = mapping();
        let extra = Mapping::from_yaml(&format!("source: notion:{ACCOUNT}/{DS}\nfields:\n{extra}"))
            .unwrap();
        m.fields.size = extra.fields.size;
        m.fields.parent = extra.fields.parent;
        m.fields.subtasks = extra.fields.subtasks;
        TaskMapper::new(container(), &m, schema).unwrap()
    }

    const SIZED: &str = "  size: { property: Size }\n  parent: { property: Parent item }\n  subtasks: { property: Sub-items }\n";
    const KID1: &str = "c0000000-0000-4000-8000-0000000000b1";
    const KID2: &str = "c0000000-0000-4000-8000-0000000000b2";

    #[test]
    fn reads_size_parent_and_subtasks_in_order() {
        let m = sized_mapper(SIZED);
        let mut p = page();
        let ids = [
            "c0000000000040008000000000000a02",
            "c0000000-0000-4000-8000-000000000a01",
        ];
        set(
            &mut p,
            "Size",
            json!({ "type": "select", "select": { "name": "⚡ Quick" } }),
        );
        set(
            &mut p,
            "Parent item",
            json!({ "type": "relation", "relation": [{ "id": ids[0] }], "has_more": false }),
        );
        set(
            &mut p,
            "Sub-items",
            json!({ "type": "relation", "relation": [{ "id": ids[1] }, { "id": ids[0] }], "has_more": false }),
        );
        let t = m.to_task(&p, &directory()).unwrap();
        assert_eq!(t.size, Some(TaskSize::Quick));
        assert_eq!(
            t.parent.as_deref(),
            Some("c0000000-0000-4000-8000-000000000a02")
        );
        assert_eq!(
            t.subtasks,
            [
                "c0000000-0000-4000-8000-000000000a01",
                "c0000000-0000-4000-8000-000000000a02"
            ]
        );
        // Mapped, so not among the other properties.
        for name in ["Size", "Parent item", "Sub-items"] {
            assert!(!t.properties.contains_key(name), "{name}");
        }
        let info = m.properties_info();
        assert_eq!(
            info.iter()
                .find(|i| i.name == "Sub-items")
                .unwrap()
                .field
                .as_deref(),
            Some("subtasks")
        );

        // A database without the properties leaves them empty.
        let t = mapper().to_task(&page(), &directory()).unwrap();
        assert_eq!((t.size, t.parent, t.subtasks.len()), (None, None, 0));
    }

    #[test]
    fn writes_size_parent_and_subtask_order() {
        let m = sized_mapper(SIZED);
        let dir = directory();
        let draft = TaskDraft {
            title: "Pack".into(),
            size: Some(TaskSize::Session),
            parent: Some(KID1.into()),
            status: Some(TaskStatus::Todo),
            ..Default::default()
        };
        let props = m.draft_properties(&draft, &dir).unwrap();
        assert_eq!(props["Size"], json!({ "select": { "name": "Session" } }));
        assert_eq!(
            props["Parent item"],
            json!({ "relation": [{ "id": KID1 }] })
        );

        let patch = TaskPatch {
            size: Some(Some(TaskSize::Quick)),
            subtasks: Some(vec![KID2.into(), KID1.into(), KID2.into()]),
            ..Default::default()
        };
        let props = m.patch_properties(&patch, &dir).unwrap();
        // Inferred from the option's name; duplicates dropped, order kept.
        assert_eq!(props["Size"], json!({ "select": { "name": "⚡ Quick" } }));
        assert_eq!(
            props["Sub-items"],
            json!({ "relation": [{ "id": KID2 }, { "id": KID1 }] })
        );
        assert!(!props.contains_key("Parent item"));

        let clear = TaskPatch {
            size: Some(None),
            parent: Some(None),
            ..Default::default()
        };
        let props = m.patch_properties(&clear, &dir).unwrap();
        assert_eq!(props["Size"], json!({ "select": null }));
        assert_eq!(props["Parent item"], json!({ "relation": [] }));
        assert!(m.writes_parent() && m.writes_subtasks());

        // Unmapped: refused, not silently dropped.
        let e = mapper().patch_properties(&patch, &dir).unwrap_err();
        assert!(e.to_string().contains("size is not mapped"), "{e}");
        assert!(!mapper().writes_parent());
    }

    #[test]
    fn sub_items_must_relate_the_database_to_itself() {
        // The fixture's Project relation points at another data source.
        let schema = fixture_schema();
        let mut m = mapping();
        m.fields.project = None;
        m.fields.parent = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  parent: {{ property: Project }}\n"
        ))
        .unwrap()
        .fields
        .parent;
        let e = TaskMapper::new(container(), &m, schema).unwrap_err();
        assert!(e.to_string().contains("sub-item relation"), "{e}");
        // A size option has to map to a size.
        let e = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  size: {{ property: Prio, values: {{ P1: huge }} }}\n"
        ))
        .map(|bad| {
            let mut m = mapping();
            m.fields.size = bad.fields.size;
            TaskMapper::new(container(), &m, fixture_schema()).unwrap_err()
        })
        .unwrap();
        assert!(e.to_string().contains("not a canonical size"), "{e}");
    }

    /// The fixture database with its own dependency relation, both sides.
    fn dependent_mapper() -> TaskMapper {
        let mut ds: Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        let rel = |id: &str| {
            json!({ "id": id, "type": "relation", "relation": {
                "database_id": "db000000-0000-4000-8000-000000000001", "data_source_id": DS,
                "type": "dual_property", "dual_property": {} } })
        };
        let props = ds["properties"].as_object_mut().unwrap();
        props.insert("Blocked by".into(), rel("bb"));
        props.insert("Blocking".into(), rel("bk"));
        props.insert(
            "Waiting On".into(),
            json!({ "id": "wo", "type": "rich_text", "rich_text": {} }),
        );
        let schema = Schema::from_data_source(&serde_json::from_value(ds).unwrap());
        let mut m = mapping();
        let extra = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  blocked_by: {{ property: Blocked by }}\n  blocking: {{ property: Blocking }}\n  waiting_on: {{ property: Waiting On }}\n"
        ))
        .unwrap();
        m.fields.blocked_by = extra.fields.blocked_by;
        m.fields.blocking = extra.fields.blocking;
        m.fields.waiting_on = extra.fields.waiting_on;
        TaskMapper::new(container(), &m, schema).unwrap()
    }

    #[test]
    fn creates_a_task_as_a_blocker_and_marks_waiting_on() {
        let m = dependent_mapper();
        let dir = directory();
        // A new task can take the other side: the tasks that wait for it.
        let draft = TaskDraft {
            title: "Get the OAuth client".into(),
            blocking: vec![KID2.into()],
            status: Some(TaskStatus::Todo),
            ..Default::default()
        };
        let props = m.draft_properties(&draft, &dir).unwrap();
        assert_eq!(props["Blocking"], json!({ "relation": [{ "id": KID2 }] }));
        assert!(!props.contains_key("Blocked by"));
        let e = mapper().draft_properties(&draft, &dir).unwrap_err();
        assert!(e.to_string().contains("blocking is not mapped"), "{e}");

        // Waiting On stays an ordinary, writable property, marked as the field.
        let info = m.properties_info();
        let w = info.iter().find(|p| p.name == "Waiting On").unwrap();
        assert_eq!((w.field.as_deref(), w.writable), (Some("waiting_on"), true));
        let mut p = page();
        set(
            &mut p,
            "Waiting On",
            json!({ "type": "rich_text", "rich_text": [{ "type": "text", "plain_text": "A reply from IT", "text": { "content": "A reply from IT" } }] }),
        );
        let t = m.to_task(&p, &dir).unwrap();
        assert_eq!(t.properties["Waiting On"], json!("A reply from IT"));
        let patch = TaskPatch {
            properties: [("Waiting On".to_owned(), json!("Test devices"))]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        assert!(
            m.patch_properties(&patch, &dir)
                .unwrap()
                .contains_key("Waiting On")
        );

        // It has to be text.
        let mut bad = mapping();
        bad.fields.waiting_on = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  waiting_on: {{ property: Prio }}\n"
        ))
        .unwrap()
        .fields
        .waiting_on;
        let e = TaskMapper::new(container(), &bad, fixture_schema()).unwrap_err();
        assert!(e.to_string().contains("cannot hold a waiting_on"), "{e}");
    }

    #[test]
    fn reads_and_writes_dependencies() {
        let m = dependent_mapper();
        let mut p = page();
        set(
            &mut p,
            "Blocked by",
            json!({ "type": "relation", "relation": [{ "id": KID1.replace('-', "") }], "has_more": false }),
        );
        set(
            &mut p,
            "Blocking",
            json!({ "type": "relation", "relation": [{ "id": KID2 }], "has_more": false }),
        );
        let t = m.to_task(&p, &directory()).unwrap();
        assert_eq!(t.blocked_by, [KID1]);
        assert_eq!(t.blocking, [KID2]);
        for name in ["Blocked by", "Blocking"] {
            assert!(!t.properties.contains_key(name), "{name}");
        }

        let dir = directory();
        let draft = TaskDraft {
            title: "Ship".into(),
            blocked_by: vec![KID1.into()],
            status: Some(TaskStatus::Todo),
            ..Default::default()
        };
        let props = m.draft_properties(&draft, &dir).unwrap();
        assert_eq!(props["Blocked by"], json!({ "relation": [{ "id": KID1 }] }));
        let clear = TaskPatch {
            blocked_by: Some(vec![]),
            ..Default::default()
        };
        let props = m.patch_properties(&clear, &dir).unwrap();
        assert_eq!(props["Blocked by"], json!({ "relation": [] }));
        assert!(m.writes_dependencies());

        // Unmapped: refused, not silently dropped.
        let e = mapper().patch_properties(&clear, &dir).unwrap_err();
        assert!(e.to_string().contains("blocked_by is not mapped"), "{e}");
        assert!(!mapper().writes_dependencies());
        let t = mapper().to_task(&page(), &directory()).unwrap();
        assert!(t.blocked_by.is_empty() && t.blocking.is_empty());
    }

    #[test]
    fn dependencies_must_relate_the_database_to_itself() {
        let mut m = mapping();
        m.fields.project = None;
        m.fields.blocked_by = Mapping::from_yaml(&format!(
            "source: notion:{ACCOUNT}/{DS}\nfields:\n  blocked_by: {{ property: Project }}\n"
        ))
        .unwrap()
        .fields
        .blocked_by;
        let e = TaskMapper::new(container(), &m, fixture_schema()).unwrap_err();
        assert!(e.to_string().contains("dependency relation"), "{e}");
    }

    #[test]
    fn infers_sizes_from_names() {
        assert_eq!(infer_size("⚡ Quick"), Some(TaskSize::Quick));
        assert_eq!(infer_size("session"), Some(TaskSize::Session));
        assert_eq!(infer_size("Feature 🏔"), Some(TaskSize::Feature));
        assert_eq!(infer_size("Large"), None);
    }
}
