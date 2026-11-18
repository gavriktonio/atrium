//! Helpers for the knowledge base (ADR 0040): Notion links to ids, and a
//! page's database properties as readable values.

use std::collections::BTreeMap;

use crate::api::{FormulaValue, Page, PropertyValue, plain_text};
use crate::schema::normalize_id;

/// The page, database or data source id in `link`: a bare id (with or
/// without hyphens), a `notion.so` / `notion.site` / `app.notion.com` URL
/// (the last 32-hex-digit run of its path, so `Title-<id>` slugs work; the
/// `?v=` view id is ignored), or a `notion:<account>/<id>` ref. `None`
/// when no id is found.
pub fn notion_id(link: &str) -> Option<String> {
    let link = link.trim();
    if link.is_empty() {
        return None;
    }
    let path = match link.split_once("://") {
        Some((_, rest)) => {
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.to_ascii_lowercase();
            let notion = host == "notion.so"
                || host.ends_with(".notion.so")
                || host.ends_with(".notion.site")
                || host == "notion.com"
                || host.ends_with(".notion.com");
            if !notion {
                return None;
            }
            path.to_owned()
        }
        None => match link.strip_prefix("notion:") {
            Some(r) => r.split_once('/').map_or(r, |(_, id)| id).to_owned(),
            None => link.split(['?', '#']).next().unwrap_or_default().to_owned(),
        },
    };
    last_hex_id(&path).map(|h| normalize_id(&h))
}

/// The last run of 32 hex digits (hyphens allowed between them) in `s`.
fn last_hex_id(s: &str) -> Option<String> {
    let mut found = None;
    let mut run = String::new();
    let flush = |run: &mut String, found: &mut Option<String>| {
        // A run longer than 32 (two ids back to back) keeps its tail.
        if run.len() >= 32 {
            *found = Some(run[run.len() - 32..].to_owned());
        }
        run.clear();
    };
    for c in s.chars() {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else if c == '-' && !run.is_empty() && run.len() < 32 {
            // Hyphens inside a dashed uuid.
            continue;
        } else {
            flush(&mut run, &mut found);
        }
    }
    flush(&mut run, &mut found);
    found
}

/// Readable values of one property: option names, dates, people's names,
/// numbers, `Yes`/`No`, URLs, file names. Relation values are page ids
/// (the caller may swap them for titles). Empty when unset or not
/// readable (buttons, unknown types).
pub fn readable_value(v: &PropertyValue) -> Vec<String> {
    use PropertyValue as P;
    fn num(n: f64) -> String {
        if n.fract() == 0.0 && n.abs() < 1e15 {
            format!("{}", n as i64)
        } else {
            format!("{n}")
        }
    }
    fn date(d: &Option<crate::api::DateValue>) -> Vec<String> {
        match d {
            None => Vec::new(),
            Some(d) => match &d.end {
                Some(end) => vec![format!("{} → {end}", d.start)],
                None => vec![d.start.clone()],
            },
        }
    }
    let one = |s: Option<String>| s.into_iter().collect::<Vec<_>>();
    let out = match v {
        P::Title(t) | P::RichText(t) => vec![plain_text(t)],
        P::Number(n) => one(n.map(num)),
        P::Select(o) | P::Status(o) => one(o.as_ref().map(|o| o.name.clone())),
        P::MultiSelect(os) => os.iter().map(|o| o.name.clone()).collect(),
        P::Date(d) => date(d),
        P::People(us) => us
            .iter()
            .map(|u| u.name.clone().unwrap_or_else(|| normalize_id(&u.id)))
            .collect(),
        P::Relation { ids, .. } => ids.iter().map(|i| normalize_id(i)).collect(),
        P::Checkbox(b) => vec![if *b { "Yes" } else { "No" }.to_owned()],
        P::Url(s) | P::Email(s) | P::PhoneNumber(s) => one(s.clone()),
        P::Files(names) => names.clone(),
        P::Formula(f) => match f {
            FormulaValue::String(s) => one(s.clone()),
            FormulaValue::Number(n) => one(n.map(num)),
            FormulaValue::Boolean(b) => one(b.map(|b| if b { "Yes" } else { "No" }.to_owned())),
            FormulaValue::Date(d) => date(d),
            FormulaValue::Other(_) => Vec::new(),
        },
        P::Rollup(_) => match v.simplify() {
            serde_json::Value::Number(n) => n.as_f64().map(num).into_iter().collect(),
            serde_json::Value::String(s) => vec![s],
            _ => Vec::new(),
        },
        P::CreatedTime(t) | P::LastEditedTime(t) => {
            one(t.map(|t| t.format("%Y-%m-%d").to_string()))
        }
        P::CreatedBy(u) | P::LastEditedBy(u) => one(u
            .as_ref()
            .map(|u| u.name.clone().unwrap_or_else(|| normalize_id(&u.id)))),
        P::UniqueId { prefix, number } => one(number.map(|n| match prefix {
            Some(p) => format!("{p}-{n}"),
            None => n.to_string(),
        })),
        P::Other { .. } => Vec::new(),
    };
    out.into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The Notion type name of a property value, e.g. `relation`.
pub fn type_name(v: &PropertyValue) -> &str {
    use PropertyValue as P;
    match v {
        P::Title(_) => "title",
        P::RichText(_) => "rich_text",
        P::Number(_) => "number",
        P::Select(_) => "select",
        P::MultiSelect(_) => "multi_select",
        P::Status(_) => "status",
        P::Date(_) => "date",
        P::People(_) => "people",
        P::Relation { .. } => "relation",
        P::Checkbox(_) => "checkbox",
        P::Url(_) => "url",
        P::Email(_) => "email",
        P::PhoneNumber(_) => "phone_number",
        P::Files(_) => "files",
        P::Formula(_) => "formula",
        P::Rollup(_) => "rollup",
        P::CreatedTime(_) => "created_time",
        P::LastEditedTime(_) => "last_edited_time",
        P::CreatedBy(_) => "created_by",
        P::LastEditedBy(_) => "last_edited_by",
        P::UniqueId { .. } => "unique_id",
        P::Other { kind, .. } => kind,
    }
}

/// A page's properties (but the title) as readable values, by name.
/// Properties without a value are left out, except checkboxes.
pub fn readable_properties(page: &Page) -> BTreeMap<String, Vec<String>> {
    page.properties
        .iter()
        .filter(|(_, v)| !matches!(v, PropertyValue::Title(_)))
        .map(|(k, v)| (k.clone(), readable_value(v)))
        .filter(|(_, v)| !v.is_empty())
        .collect()
}

// ---- Writing (ADR 0040, part 3) ----

/// The Notion payload that sets a knowledge row's property `p` to `value`,
/// as task properties by name are written: select, multi-select and status
/// values must name an existing option, people are person ids of the
/// directory, relations are page ids. Errors name the property and, for
/// options, list the ones there are.
pub fn encode_property(
    account: &str,
    p: &crate::api::PropertySchema,
    value: &serde_json::Value,
    dir: &crate::Directory,
) -> atrium_core::Result<serde_json::Value> {
    crate::engine::encode_property(account, p, value, dir)
}

/// Whether a property of this type can be written by name.
pub fn writable_property(kind: &crate::api::PropertyKind) -> bool {
    crate::engine::writable_kind(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "1a2b3c4d-5e6f-4a1b-8c2d-3e4f5a6b7c8d";

    #[test]
    fn ids_are_found_in_links() {
        for link in [
            ID,
            "1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d",
            "https://www.notion.so/acme/Hosting-decisions-1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d",
            "https://www.notion.so/1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d?v=ffffffffffffffffffffffffffffffff",
            "https://app.notion.com/p/1A2B3C4D5E6F4A1B8C2D3E4F5A6B7C8D",
            "https://acme.notion.site/Wiki-1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d#heading",
            "notion:personal/1a2b3c4d-5e6f-4a1b-8c2d-3e4f5a6b7c8d",
            " notion.so/1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d ",
        ] {
            assert_eq!(notion_id(link).as_deref(), Some(ID), "{link}");
        }
        for link in [
            "",
            "https://example.com/1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d",
            "https://www.notion.so/acme/Untitled",
            "not an id",
        ] {
            assert_eq!(notion_id(link), None, "{link}");
        }
    }

    #[test]
    fn properties_become_readable_values() {
        let page: Page = serde_json::from_value(json!({
            "object": "page",
            "id": ID,
            "created_time": "2026-11-01T10:00:00.000Z",
            "last_edited_time": "2026-11-02T10:00:00.000Z",
            "parent": { "type": "workspace", "workspace": true },
            "properties": {
                "Name": { "id": "title", "type": "title", "title": [{ "type": "text", "plain_text": "Rent a VPS" }] },
                "Status": { "id": "s", "type": "status", "status": { "name": "Accepted" } },
                "Tags": { "id": "t", "type": "multi_select", "multi_select": [{ "name": "hosting" }, { "name": "cost" }] },
                "Cost": { "id": "c", "type": "number", "number": 12.0 },
                "Decided": { "id": "d", "type": "date", "date": { "start": "2026-10-30" } },
                "Owner": { "id": "o", "type": "people", "people": [{ "id": "u1", "name": "Robin" }] },
                "Final": { "id": "f", "type": "checkbox", "checkbox": false },
                "Notes": { "id": "n", "type": "rich_text", "rich_text": [] },
                "Link": { "id": "l", "type": "url", "url": "https://example.org" },
                "Related": { "id": "r", "type": "relation", "relation": [{ "id": "ffffffffffffffffffffffffffffffff" }] }
            }
        }))
        .unwrap();
        let p = readable_properties(&page);
        assert_eq!(p["Status"], ["Accepted"]);
        assert_eq!(p["Tags"], ["hosting", "cost"]);
        assert_eq!(p["Cost"], ["12"]);
        assert_eq!(p["Decided"], ["2026-10-30"]);
        assert_eq!(p["Owner"], ["Robin"]);
        assert_eq!(p["Final"], ["No"]);
        assert_eq!(p["Link"], ["https://example.org"]);
        assert_eq!(p["Related"], ["ffffffff-ffff-ffff-ffff-ffffffffffff"]);
        assert!(!p.contains_key("Notes") && !p.contains_key("Name"));
        assert_eq!(type_name(&page.properties["Related"]), "relation");
    }
}
