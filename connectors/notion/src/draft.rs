//! Drafts a mapping YAML skeleton from a schema, for a human or an AI to
//! finish. The output is deterministic: the same schema gives the same text.

use std::fmt::Write as _;

use crate::api::{PropertyKind, PropertySchema};
use crate::connector::DEFAULT_KEY_PROPERTIES;
use crate::engine::events::infer_kind;
use crate::engine::{canonical_name, infer_priority, infer_size, infer_status};
use crate::schema::Schema;
use crate::schema::same_id;

/// YAML double-quoted scalar. JSON string escapes are valid YAML.
fn q(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

fn find<'a>(
    schema: &'a Schema,
    taken: &[&str],
    kinds: fn(&PropertyKind) -> bool,
    words: &[&str],
) -> Option<&'a PropertySchema> {
    let candidates: Vec<&PropertySchema> = schema
        .properties
        .iter()
        .filter(|p| kinds(&p.kind) && !taken.contains(&p.name.as_str()))
        .collect();
    words.iter().find_map(|w| {
        candidates
            .iter()
            .find(|p| p.name.to_lowercase().contains(w))
            .copied()
    })
}

/// Writes `values: { ... }` for every option the heuristics recognise and a
/// `# TODO` comment listing the rest.
fn value_lines(
    out: &mut String,
    p: &PropertySchema,
    infer: impl Fn(&str, &PropertySchema) -> Option<String>,
) {
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    for o in p.kind.option_names() {
        match infer(o, p) {
            Some(c) => known.push(format!("{}: {c}", q(o))),
            None => unknown.push(q(o)),
        }
    }
    let _ = write!(out, ", values: {{ {} }} }}", known.join(", "));
    if !unknown.is_empty() {
        let _ = write!(out, "  # TODO map: {}", unknown.join(", "));
    }
}

fn status_group<'a>(p: &'a PropertySchema, option: &str) -> Option<&'a str> {
    let PropertyKind::Status { options, groups } = &p.kind else {
        return None;
    };
    let id = options.iter().find(|o| o.name == option)?.id.as_ref()?;
    groups
        .iter()
        .find(|g| g.option_ids.contains(id))
        .map(|g| g.name.as_str())
}

pub fn draft_mapping(account: &str, schema: &Schema) -> String {
    use PropertyKind as K;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Draft mapping for data source {:?}. Review before use.",
        schema.name
    );
    let _ = writeln!(
        out,
        "# Canonical status: todo, in_progress, blocked, done, cancelled"
    );
    let _ = writeln!(out, "# Canonical priority: urgent, high, medium, low");
    let _ = writeln!(out, "source: notion:{account}/{}", schema.data_source_id);
    let _ = writeln!(out, "fields:");

    let mut taken: Vec<&str> = Vec::new();
    if let Some(p) = schema.title_property() {
        let _ = writeln!(out, "  title:    {{ property: {} }}", q(&p.name));
        taken.push(&p.name);
    }

    let status = find(schema, &taken, |k| matches!(k, K::Status { .. }), &[""])
        .or_else(|| {
            find(
                schema,
                &taken,
                |k| matches!(k, K::Select { .. }),
                &["status", "stage", "state"],
            )
        })
        .or_else(|| {
            find(
                schema,
                &taken,
                |k| matches!(k, K::Checkbox),
                &["done", "complete", "finished", ""],
            )
        });
    match status {
        Some(p) if matches!(p.kind, K::Checkbox) => {
            let _ = writeln!(
                out,
                "  status:   {{ property: {} }}  # checked = done",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        Some(p) => {
            let _ = write!(out, "  status:   {{ property: {}", q(&p.name));
            value_lines(&mut out, p, |o, p| {
                infer_status(o, status_group(p, o)).map(|s| canonical_name(&s))
            });
            out.push('\n');
            taken.push(&p.name);
        }
        None => out.push_str("  # status: no status, select or checkbox property found\n"),
    }

    match find(
        schema,
        &taken,
        |k| matches!(k, K::Select { .. } | K::Status { .. }),
        &["prio", "importance", "urgency"],
    ) {
        Some(p) => {
            let _ = write!(out, "  priority: {{ property: {}", q(&p.name));
            value_lines(&mut out, p, |o, _| {
                infer_priority(o).map(|s| canonical_name(&s))
            });
            out.push('\n');
            taken.push(&p.name);
        }
        None => out.push_str("  # priority: no priority property found\n"),
    }

    match find(
        schema,
        &taken,
        |k| matches!(k, K::Date),
        &["due", "deadline", "срок", "date", "when", ""],
    ) {
        Some(p) => {
            let _ = writeln!(out, "  due:      {{ property: {} }}", q(&p.name));
            taken.push(&p.name);
        }
        None => out.push_str("  # due: no date property found\n"),
    }

    match find(
        schema,
        &taken,
        |k| matches!(k, K::Relation { .. }),
        &["project", "проект"],
    )
    .or_else(|| {
        find(
            schema,
            &taken,
            |k| matches!(k, K::Select { .. }),
            &["project", "проект"],
        )
    }) {
        Some(p) if matches!(p.kind, K::Relation { .. }) => {
            let _ = writeln!(
                out,
                "  project:  {{ property: {}, relation: projects }}",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        Some(p) => {
            let _ = writeln!(
                out,
                "  project:  {{ property: {}, values: {{}} }}  # TODO map options to project ids",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        None => out.push_str(
            "  # project: none found; the project page that holds this database is used\n",
        ),
    }

    match find(
        schema,
        &taken,
        |k| matches!(k, K::People),
        &["assign", "owner", "responsible", "who", ""],
    ) {
        Some(p) => {
            let _ = writeln!(
                out,
                "  assignee: {{ property: {}, people: true }}",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        None => out.push_str("  # assignee: no people property found\n"),
    }

    // Size, sub-items (ADR 0022) and dependencies (ADR 0028): only when
    // the database has them.
    if let Some(p) = find(
        schema,
        &taken,
        |k| matches!(k, K::Select { .. } | K::Status { .. }),
        &["size"],
    ) {
        let _ = write!(out, "  size:     {{ property: {}", q(&p.name));
        value_lines(&mut out, p, |o, _| {
            infer_size(o).map(|s| canonical_name(&s))
        });
        out.push('\n');
        taken.push(&p.name);
    }
    let own = |p: &&PropertySchema| {
        matches!(&p.kind, K::Relation { data_source_id: Some(id), .. } if same_id(id, &schema.data_source_id))
            && !taken.contains(&p.name.as_str())
    };
    let mut own_relations: Vec<&PropertySchema> = schema.properties.iter().filter(own).collect();
    let pairs: [(&str, &[&str]); 4] = [
        ("parent", &["parent"]),
        ("subtasks", &["sub"]),
        ("blocked_by", &["blocked by", "depends on", "waiting on"]),
        ("blocking", &["blocking", "blocks", "precursor"]),
    ];
    for (field, words) in pairs {
        if let Some(i) = own_relations.iter().position(|p| {
            let n = p.name.to_lowercase();
            words.iter().any(|w| n.contains(w))
        }) {
            let p = own_relations.remove(i);
            let _ = writeln!(
                out,
                "  {field}:{} {{ property: {} }}",
                " ".repeat(8usize.saturating_sub(field.len())),
                q(&p.name)
            );
            taken.push(&p.name);
        }
    }
    // Text for what a task waits for that is not a task (ADR 0032).
    if let Some(p) = find(
        schema,
        &taken,
        |k| matches!(k, K::RichText),
        &["waiting on", "waiting for"],
    ) {
        let _ = writeln!(out, "  waiting_on: {{ property: {} }}", q(&p.name));
        taken.push(&p.name);
    }

    let rest: Vec<String> = schema
        .properties
        .iter()
        .filter(|p| !taken.contains(&p.name.as_str()))
        .filter(|p| {
            !matches!(
                p.kind,
                K::CreatedTime | K::LastEditedTime | K::CreatedBy | K::LastEditedBy
            )
        })
        .filter(|p| !DEFAULT_KEY_PROPERTIES.contains(&p.name.to_lowercase().as_str()))
        .map(|p| q(&p.name))
        .collect();
    let _ = writeln!(out, "passthrough: [{}]", rest.join(", "));
    out
}

/// Drafts an `entity: events` mapping for a calendar data source
/// (ADR 0016). `timezone` is written as the calendar's zone.
pub fn draft_event_mapping(account: &str, schema: &Schema, timezone: Option<&str>) -> String {
    use PropertyKind as K;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Draft events mapping for calendar {:?}. Review before use.",
        schema.name
    );
    let _ = writeln!(out, "# Canonical kind: meeting, time_off, deadline, other");
    let _ = writeln!(out, "source: notion:{account}/{}", schema.data_source_id);
    let _ = writeln!(out, "entity: events");
    match timezone {
        Some(tz) => {
            let _ = writeln!(
                out,
                "timezone: {}  # times are written and read in this zone",
                q(tz)
            );
        }
        None => out.push_str("# timezone: \"Europe/Amsterdam\"  # default: hub.timezone\n"),
    }
    let _ = writeln!(out, "fields:");

    let mut taken: Vec<&str> = Vec::new();
    if let Some(p) = schema.title_property() {
        let _ = writeln!(out, "  title:     {{ property: {} }}", q(&p.name));
        taken.push(&p.name);
    }
    match find(
        schema,
        &taken,
        |k| matches!(k, K::Date),
        &["date", "when", "time", "start", "datum", ""],
    ) {
        Some(p) => {
            let _ = writeln!(out, "  when:      {{ property: {} }}", q(&p.name));
            taken.push(&p.name);
        }
        None => out.push_str("  # when: no date property found; an events mapping needs one\n"),
    }
    if let Some(p) = find(
        schema,
        &taken,
        |k| matches!(k, K::Date),
        &["end", "until", "to"],
    ) {
        let _ = writeln!(out, "  end:       {{ property: {} }}", q(&p.name));
        taken.push(&p.name);
    }
    match find(
        schema,
        &taken,
        |k| {
            matches!(
                k,
                K::Select { .. } | K::Status { .. } | K::MultiSelect { .. }
            )
        },
        &["type", "kind", "category", "soort"],
    ) {
        Some(p) => {
            let _ = write!(out, "  kind:      {{ property: {}", q(&p.name));
            value_lines(&mut out, p, |o, _| {
                infer_kind(o).map(|k| canonical_name(&k))
            });
            out.push('\n');
            taken.push(&p.name);
        }
        None => out.push_str("  # kind: no type property found\n"),
    }
    match find(
        schema,
        &taken,
        |k| {
            matches!(
                k,
                K::Relation { .. } | K::Select { .. } | K::MultiSelect { .. }
            )
        },
        &["project", "проект"],
    ) {
        Some(p) if matches!(p.kind, K::Relation { .. }) => {
            let _ = writeln!(
                out,
                "  project:   {{ property: {}, relation: projects }}",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        Some(p) => {
            let _ = writeln!(
                out,
                "  project:   {{ property: {} }}  # options match project names; map others in values",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        None => out.push_str(
            "  # project: none found; the project page that holds this calendar is used\n",
        ),
    }
    match find(
        schema,
        &taken,
        |k| matches!(k, K::People),
        &["attend", "people", "who", "particip", "with", ""],
    ) {
        Some(p) => {
            let _ = writeln!(
                out,
                "  attendees: {{ property: {}, people: true }}",
                q(&p.name)
            );
            taken.push(&p.name);
        }
        None => out.push_str("  # attendees: no people property found\n"),
    }
    if let Some(p) = find(
        schema,
        &taken,
        |k| matches!(k, K::RichText | K::Select { .. } | K::Url),
        &["location", "where", "place", "room", "link"],
    ) {
        let _ = writeln!(out, "  location:  {{ property: {} }}", q(&p.name));
        taken.push(&p.name);
    }
    let rest: Vec<String> = schema
        .properties
        .iter()
        .filter(|p| !taken.contains(&p.name.as_str()))
        .filter(|p| {
            !matches!(
                p.kind,
                K::CreatedTime | K::LastEditedTime | K::CreatedBy | K::LastEditedBy
            )
        })
        .filter(|p| !DEFAULT_KEY_PROPERTIES.contains(&p.name.to_lowercase().as_str()))
        .map(|p| q(&p.name))
        .collect();
    let _ = writeln!(out, "passthrough: [{}]", rest.join(", "));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::TaskMapper;
    use crate::schema::fixture_schema;
    use atrium_core::mapping::Mapping;
    use atrium_core::model::ContainerRef;

    #[test]
    fn drafts_fixture_mapping() {
        let yaml = draft_mapping("work", &fixture_schema());
        let expected = r#"# Draft mapping for data source "Tasks". Review before use.
# Canonical status: todo, in_progress, blocked, done, cancelled
# Canonical priority: urgent, high, medium, low
source: notion:work/d5000000-0000-4000-8000-000000000001
fields:
  title:    { property: "Name" }
  status:   { property: "Stage", values: { "Backlog": todo, "Doing": in_progress, "Blocked": blocked, "Done ✅": done, "Archived": done } }
  priority: { property: "Prio", values: { "P0": urgent, "P1": high, "P2": medium, "P3": low } }
  due:      { property: "Deadline" }
  project:  { property: "Project", relation: projects }
  assignee: { property: "Owner", people: true }
passthrough: ["Estimate", "Late", "Sprint", "Ticket"]
"#;
        assert_eq!(yaml, expected);
    }

    #[test]
    fn draft_parses_and_binds() {
        let schema = fixture_schema();
        let yaml = draft_mapping("work", &schema);
        let m = Mapping::from_yaml(&yaml).unwrap();
        let c = ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: schema.data_source_id.clone(),
        };
        let mapper = TaskMapper::new(c, &m, schema).unwrap();
        assert!(mapper.warnings().is_empty(), "{:?}", mapper.warnings());
    }

    #[test]
    fn drafts_an_events_mapping_that_binds() {
        let raw = serde_json::json!({
            "object": "data_source", "id": "e0000000-0000-4000-8000-000000000001",
            "title": [{ "plain_text": "TRL Calendar" }],
            "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-000000000002" },
            "properties": {
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Date": { "id": "d", "name": "Date", "type": "date", "date": {} },
                "Type": { "id": "t", "name": "Type", "type": "select", "select": { "options": [
                    { "name": "Meeting" }, { "name": "Holiday" }, { "name": "Deadline" } ] } },
                "Project": { "id": "p", "name": "Project", "type": "multi_select", "multi_select": { "options": [] } },
                "People": { "id": "u", "name": "People", "type": "people", "people": {} },
                "Notes": { "id": "n", "name": "Notes", "type": "rich_text", "rich_text": {} }
            }
        });
        let schema = Schema::from_data_source(&serde_json::from_value(raw).unwrap());
        let yaml = draft_event_mapping("work", &schema, Some("Europe/Amsterdam"));
        assert!(yaml.contains(r#"kind:      { property: "Type", values: { "Meeting": meeting, "Holiday": time_off, "Deadline": deadline } }"#), "{yaml}");
        assert!(yaml.contains(r#"passthrough: ["Notes"]"#), "{yaml}");
        let m = Mapping::from_yaml(&yaml).unwrap();
        let c = ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: schema.data_source_id.clone(),
        };
        let mapper =
            crate::engine::events::EventMapper::new(c, &m, schema, chrono_tz::UTC).unwrap();
        assert_eq!(mapper.timezone(), chrono_tz::Europe::Amsterdam);
        assert_eq!(mapper.fields(), ["kind", "project", "attendees"]);
    }

    #[test]
    fn drafts_size_and_sub_items() {
        let mut raw: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        let ds = raw["id"].clone();
        let props = raw["properties"].as_object_mut().unwrap();
        props.insert(
            "Size".into(),
            serde_json::json!({ "id": "s", "type": "select", "select": { "options": [
            { "name": "Quick" }, { "name": "Session" }, { "name": "Feature" } ] } }),
        );
        for (id, name) in [("pa", "Parent item"), ("su", "Sub-items")] {
            props.insert(
                name.into(),
                serde_json::json!({ "id": id, "type": "relation", "relation": {
                "data_source_id": ds, "type": "dual_property", "dual_property": {} } }),
            );
        }
        let schema = Schema::from_data_source(&serde_json::from_value(raw).unwrap());
        let yaml = draft_mapping("work", &schema);
        assert!(yaml.contains(r#"  size:     { property: "Size", values: { "Quick": quick, "Session": session, "Feature": feature } }"#), "{yaml}");
        assert!(
            yaml.contains(r#"  parent:   { property: "Parent item" }"#),
            "{yaml}"
        );
        assert!(
            yaml.contains(r#"  subtasks: { property: "Sub-items" }"#),
            "{yaml}"
        );
        let m = Mapping::from_yaml(&yaml).unwrap();
        let c = ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: schema.data_source_id.clone(),
        };
        let mapper = TaskMapper::new(c, &m, schema).unwrap();
        assert!(mapper.writes_parent() && mapper.writes_subtasks());
    }

    #[test]
    fn drafts_dependencies() {
        let mut raw: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        let ds = raw["id"].clone();
        let props = raw["properties"].as_object_mut().unwrap();
        for (id, name) in [("de", "Depends on"), ("pr", "Precursor to")] {
            props.insert(
                name.into(),
                serde_json::json!({ "id": id, "type": "relation", "relation": {
                "data_source_id": ds, "type": "dual_property", "dual_property": {} } }),
            );
        }
        props.insert(
            "Waiting On".into(),
            serde_json::json!({ "id": "wo", "type": "rich_text", "rich_text": {} }),
        );
        let schema = Schema::from_data_source(&serde_json::from_value(raw).unwrap());
        let yaml = draft_mapping("work", &schema);
        assert!(
            yaml.contains(r#"  waiting_on: { property: "Waiting On" }"#),
            "{yaml}"
        );
        assert!(
            yaml.contains(r#"  blocked_by: { property: "Depends on" }"#),
            "{yaml}"
        );
        assert!(
            yaml.contains(r#"  blocking: { property: "Precursor to" }"#),
            "{yaml}"
        );
        let m = Mapping::from_yaml(&yaml).unwrap();
        let c = ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: schema.data_source_id.clone(),
        };
        let mapper = TaskMapper::new(c, &m, schema).unwrap();
        assert!(mapper.writes_dependencies() && !mapper.writes_parent());
    }

    #[test]
    fn quotes_awkward_names() {
        assert_eq!(q("a \"b\": c"), r#""a \"b\": c""#);
    }
}
