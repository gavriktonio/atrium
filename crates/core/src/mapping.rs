//! The per-container mapping file format (`config/mappings/*.yaml`).
//!
//! A mapping translates one source container's properties to canonical
//! fields in both directions. A container holds tasks (the default) or
//! calendar entries (`entity: events`, read only). The engine that applies it lives with the
//! connector that needs it; this module only fixes the file format.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    /// `<connector>:<account>/<container_id>`, e.g. `notion:work/1f2e...`.
    pub source: String,
    /// What the container holds.
    #[serde(default, skip_serializing_if = "Entity::is_tasks")]
    pub entity: Entity,
    /// Events: the calendar's IANA time zone. Times without an offset are
    /// read in it and times are written in it. Default: `hub.timezone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub fields: FieldMappings,
    /// Source properties kept as-is in `extra` and shown in the UI.
    #[serde(default)]
    pub passthrough: Vec<String>,
    /// Properties the apps always show on a task, empty or not, so they
    /// can be filled in without looking for them (`databases.get` marks
    /// them `pinned`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
    /// The prefix of this database's task keys (`VOP` in `VOP-42`): 1–6
    /// ASCII letters. Derived from the database's name when absent.
    #[serde(default)]
    pub key_prefix: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entity {
    #[default]
    Tasks,
    /// Calendar entries ([`crate::model::Event`]).
    Events,
}

impl Entity {
    pub fn is_tasks(&self) -> bool {
        *self == Self::Tasks
    }
}

/// The fields a mapping may set. Tasks use `title`, `status`, `priority`,
/// `due`, `project`, `assignee`, `size`, `parent`, `subtasks`, `blocked_by`,
/// `blocking` and `waiting_on`; events
/// use `title`, `when`, `end`,
/// `kind`, `project`, `attendees` and `location`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldMappings {
    pub title: Option<FieldMapping>,
    pub status: Option<FieldMapping>,
    pub priority: Option<FieldMapping>,
    pub due: Option<FieldMapping>,
    pub project: Option<FieldMapping>,
    pub assignee: Option<FieldMapping>,
    /// Tasks: the task's own effort; `values` map options to `quick`,
    /// `session` or `feature` (inferred from the names when empty).
    pub size: Option<FieldMapping>,
    /// Tasks: the self-relation to the parent task (Notion's `Parent item`).
    pub parent: Option<FieldMapping>,
    /// Tasks: the other side of it, the subtasks in order (`Sub-items`).
    pub subtasks: Option<FieldMapping>,
    /// Tasks: the self-relation to the tasks that have to be finished
    /// first (Notion's dependencies: `Blocked by`, or `Depends on`).
    pub blocked_by: Option<FieldMapping>,
    /// Tasks: the other side of it, the tasks this one holds up
    /// (`Blocking`, or `Precursor to`).
    pub blocking: Option<FieldMapping>,
    /// Tasks: free text for what a task waits for that is not a task (a
    /// reply, a delivery; Notion's `Waiting On`). It stays among the
    /// task's other `properties` and is written through them; the
    /// database's properties mark it as this field.
    pub waiting_on: Option<FieldMapping>,
    /// Events: the date or date range (a range's end is the event's end).
    pub when: Option<FieldMapping>,
    /// Events: a separate end date, for sources that keep it apart.
    pub end: Option<FieldMapping>,
    /// Events: what the entry is; `values` map options to `meeting`,
    /// `time_off`, `deadline` or `other`.
    pub kind: Option<FieldMapping>,
    pub attendees: Option<FieldMapping>,
    pub location: Option<FieldMapping>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldMapping {
    /// Source property name.
    pub property: String,
    /// Source value → canonical value (e.g. `"P1": high`). Writing uses the
    /// first source value that maps to a canonical value.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// The property is a relation to entities of this kind (e.g. `projects`).
    pub relation: Option<String>,
    /// The property holds users of the source system.
    #[serde(default)]
    pub people: bool,
}

impl Mapping {
    pub fn from_yaml(text: &str) -> Result<Self> {
        serde_yaml_ng::from_str(text).map_err(|e| Error::Mapping(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_mapping() {
        let m = Mapping::from_yaml(include_str!("../../../config/mappings/example.yaml")).unwrap();
        let prio = m.fields.priority.unwrap();
        assert_eq!(prio.values["P1"], "high");
        assert!(m.fields.assignee.unwrap().people);
        assert_eq!(m.passthrough, ["Sprint", "Estimate"]);
        assert_eq!(m.entity, Entity::Tasks);
        assert_eq!(m.fields.size.unwrap().values["Session"], "session");
        assert_eq!(m.fields.parent.unwrap().property, "Parent item");
        assert_eq!(m.fields.subtasks.unwrap().property, "Sub-items");
        assert_eq!(m.fields.blocked_by.unwrap().property, "Blocked by");
        assert_eq!(m.fields.blocking.unwrap().property, "Blocking");
        assert_eq!(m.fields.waiting_on.unwrap().property, "Waiting On");
    }

    #[test]
    fn parses_example_event_mapping() {
        let m = Mapping::from_yaml(include_str!(
            "../../../config/mappings/example-calendar.yaml"
        ))
        .unwrap();
        assert_eq!(m.entity, Entity::Events);
        assert_eq!(m.fields.when.unwrap().property, "Date");
        assert_eq!(m.fields.kind.unwrap().values["Holiday"], "time_off");
        assert!(m.fields.attendees.unwrap().people);
    }
}
