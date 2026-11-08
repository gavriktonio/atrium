//! Schema introspection: a data source's properties, their types and their
//! select/status options, in a stable order.

use serde::Serialize;

use crate::api::{DataSource, PropertyKind, PropertySchema};

/// Notion ids appear with and without hyphens. This returns the hyphenated
/// lower-case form for 32-hex-digit ids and the input unchanged otherwise.
pub fn normalize_id(id: &str) -> String {
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    if hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let h = hex.to_ascii_lowercase();
        format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32]
        )
    } else {
        id.to_owned()
    }
}

pub fn same_id(a: &str, b: &str) -> bool {
    normalize_id(a) == normalize_id(b)
}

#[derive(Debug, Clone)]
pub struct Schema {
    pub data_source_id: String,
    pub database_id: Option<String>,
    pub name: String,
    pub url: Option<String>,
    /// Title property first, then by name.
    pub properties: Vec<PropertySchema>,
}

/// A property as printed by the dev CLI.
#[derive(Debug, Clone, Serialize)]
pub struct PropertySummary {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Status options grouped as Notion shows them, e.g. `Complete: Done, Archived`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
}

impl Schema {
    pub fn from_data_source(ds: &DataSource) -> Self {
        let mut properties: Vec<PropertySchema> = ds.properties.values().cloned().collect();
        properties.sort_by(|a, b| {
            let rank = |p: &PropertySchema| !matches!(p.kind, PropertyKind::Title);
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });
        Self {
            data_source_id: ds.id.clone(),
            database_id: ds.database_id().map(str::to_owned),
            name: ds.name(),
            url: ds.url.clone(),
            properties,
        }
    }

    pub fn get(&self, name: &str) -> Option<&PropertySchema> {
        self.properties.iter().find(|p| p.name == name)
    }

    pub fn title_property(&self) -> Option<&PropertySchema> {
        self.properties
            .iter()
            .find(|p| matches!(p.kind, PropertyKind::Title))
    }

    pub fn summary(&self) -> Vec<PropertySummary> {
        self.properties
            .iter()
            .map(|p| PropertySummary {
                name: p.name.clone(),
                kind: p.kind.type_name().to_owned(),
                options: p
                    .kind
                    .option_names()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                groups: match &p.kind {
                    PropertyKind::Status { options, groups } => groups
                        .iter()
                        .map(|g| {
                            let names: Vec<&str> = options
                                .iter()
                                .filter(|o| {
                                    o.id.as_ref().is_some_and(|id| g.option_ids.contains(id))
                                })
                                .map(|o| o.name.as_str())
                                .collect();
                            format!("{}: {}", g.name, names.join(", "))
                        })
                        .collect(),
                    _ => Vec::new(),
                },
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) fn fixture_schema() -> Schema {
    let ds: DataSource =
        serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
    Schema::from_data_source(&ds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_ids() {
        assert_eq!(
            normalize_id("1F2E3D4C5B6A79880000111122223333"),
            "1f2e3d4c-5b6a-7988-0000-111122223333"
        );
        assert!(same_id(
            "1f2e3d4c-5b6a-7988-0000-111122223333",
            "1f2e3d4c5b6a79880000111122223333"
        ));
        assert_eq!(normalize_id("not-an-id"), "not-an-id");
    }

    #[test]
    fn orders_title_first_then_by_name() {
        let s = fixture_schema();
        let names: Vec<_> = s.properties.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names[0], "Name");
        assert_eq!(names[1..4], ["Created", "Deadline", "Estimate"]);
        assert_eq!(s.title_property().unwrap().name, "Name");
    }

    #[test]
    fn summarises_status_groups() {
        let s = fixture_schema();
        let stage = s.summary().into_iter().find(|p| p.name == "Stage").unwrap();
        assert_eq!(stage.kind, "status");
        assert_eq!(
            stage.groups,
            [
                "To-do: Backlog",
                "In progress: Doing, Blocked",
                "Complete: Done ✅, Archived"
            ]
        );
    }
}
