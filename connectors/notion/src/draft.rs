//! Drafts a mapping YAML skeleton from a schema, for a human or an AI to
//! finish. The output is deterministic: the same schema gives the same text.

use std::fmt::Write as _;

use crate::api::{PropertyKind, PropertySchema};
use crate::connector::DEFAULT_KEY_PROPERTIES;
use crate::engine::{canonical_name, infer_priority, infer_status};
use crate::schema::Schema;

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
    use lifehub_core::mapping::Mapping;
    use lifehub_core::model::ContainerRef;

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
    fn quotes_awkward_names() {
        assert_eq!(q("a \"b\": c"), r#""a \"b\": c""#);
    }
}
