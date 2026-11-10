//! The per-container mapping file format (`config/mappings/*.yaml`).
//!
//! A mapping translates one source container's properties to canonical
//! fields in both directions. The engine that applies it lives with the
//! connector that needs it; this module only fixes the file format.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    /// `<connector>:<account>/<container_id>`, e.g. `notion:work/1f2e...`.
    pub source: String,
    pub fields: FieldMappings,
    /// Source properties kept as-is in `extra` and shown in the UI.
    #[serde(default)]
    pub passthrough: Vec<String>,
    /// The prefix of this database's task keys (`VOP` in `VOP-42`): 1–6
    /// ASCII letters. Derived from the database's name when absent.
    #[serde(default)]
    pub key_prefix: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldMappings {
    pub title: Option<FieldMapping>,
    pub status: Option<FieldMapping>,
    pub priority: Option<FieldMapping>,
    pub due: Option<FieldMapping>,
    pub project: Option<FieldMapping>,
    pub assignee: Option<FieldMapping>,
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
    }
}
