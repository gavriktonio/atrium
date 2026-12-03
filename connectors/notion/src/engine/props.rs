//! Properties no canonical field is mapped to: read as simple JSON values
//! ([`atrium_core::model::Task::properties`]), written by name, and
//! described for clients (`databases.get`).
//!
//! Values are what [`PropertyValue::simplify`] gives, except that people
//! read as person ids (`alex`, or `notion-user:<id>` for users the
//! directory does not know) and relations as normalised page ids, so every
//! writable value round-trips. Select, multi-select and status values must
//! name an existing option: a typo never adds an option to the schema.

use atrium_core::api::{PropertyInfo, StatusOption};
use atrium_core::model::TaskStatus;
use atrium_core::{Error, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use serde_json::{Value, json};

use super::{Directory, UNRESOLVED_USER_PREFIX};
use crate::api::{PropertyKind, PropertySchema, PropertyValue, SelectOption, write};
use crate::schema::normalize_id;

/// The simple JSON value of a property.
pub(super) fn read(account: &str, v: &PropertyValue, dir: &Directory) -> Value {
    match v {
        PropertyValue::People(users) => users
            .iter()
            .map(|u| Value::String(person_id(account, &u.id, dir)))
            .collect(),
        PropertyValue::CreatedBy(Some(u)) | PropertyValue::LastEditedBy(Some(u)) => {
            Value::String(person_id(account, &u.id, dir))
        }
        PropertyValue::Relation { ids, .. } => {
            ids.iter().map(|i| Value::String(normalize_id(i))).collect()
        }
        other => other.simplify(),
    }
}

fn person_id(account: &str, user: &str, dir: &Directory) -> String {
    match dir.person_for_user(account, user) {
        Some(p) => p.id.clone(),
        None => format!("{UNRESOLVED_USER_PREFIX}{}", normalize_id(user)),
    }
}

/// Whether a write can set a property of this type by name.
pub(super) fn writable_kind(kind: &PropertyKind) -> bool {
    use PropertyKind as K;
    matches!(
        kind,
        K::RichText
            | K::Number
            | K::Select { .. }
            | K::MultiSelect { .. }
            | K::Status { .. }
            | K::Date
            | K::Checkbox
            | K::Url
            | K::Email
            | K::PhoneNumber
            | K::People
            | K::Relation { .. }
    )
}

/// The Notion payload that sets property `p` to `value`.
pub(super) fn encode(
    account: &str,
    p: &PropertySchema,
    value: &Value,
    dir: &Directory,
) -> Result<Value> {
    use PropertyKind as K;
    let err = |msg: String| {
        Error::Mapping(format!(
            "property {:?} ({}): {msg}",
            p.name,
            p.kind.type_name()
        ))
    };
    let text = |v: &Value| -> Result<Option<String>> {
        match v {
            Value::Null => Ok(None),
            Value::String(s) if s.is_empty() => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            Value::Number(_) | Value::Bool(_) => Ok(Some(v.to_string())),
            _ => Err(err("give a string or null".into())),
        }
    };
    let list = |v: &Value| -> Result<Vec<String>> {
        match v {
            Value::Null => Ok(Vec::new()),
            Value::String(s) => Ok(vec![s.clone()]),
            Value::Array(items) => items
                .iter()
                .map(|i| {
                    i.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| err("give a list of strings".into()))
                })
                .collect(),
            _ => Err(err("give a list of strings, or null".into())),
        }
    };
    Ok(match &p.kind {
        K::RichText => json!({ "rich_text": write::rich_text(&text(value)?.unwrap_or_default()) }),
        K::Number => match value {
            Value::Null => json!({ "number": null }),
            Value::Number(n) => json!({ "number": n }),
            Value::String(s) => {
                let n: f64 = s
                    .trim()
                    .parse()
                    .map_err(|_| err(format!("{s:?} is not a number")))?;
                json!({ "number": n })
            }
            _ => return Err(err("give a number or null".into())),
        },
        K::Select { options } => match text(value)? {
            None => json!({ "select": null }),
            Some(n) => json!({ "select": { "name": option(options, &n).map_err(err)? } }),
        },
        K::Status { options, .. } => match text(value)? {
            None => return Err(err("a status cannot be empty".into())),
            Some(n) => json!({ "status": { "name": option(options, &n).map_err(err)? } }),
        },
        K::MultiSelect { options } => {
            let names = list(value)?
                .iter()
                .map(|n| option(options, n).map(|o| json!({ "name": o })))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(err)?;
            json!({ "multi_select": names })
        }
        K::Date => match value {
            Value::Null => json!({ "date": null }),
            Value::String(s) if s.is_empty() => json!({ "date": null }),
            Value::String(s) => json!({ "date": { "start": date(s).map_err(err)? } }),
            Value::Object(o) => {
                let start = o
                    .get("start")
                    .and_then(Value::as_str)
                    .ok_or_else(|| err("a date range needs a start".into()))?;
                let end = match o.get("end") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(e)) => Some(date(e).map_err(err)?),
                    Some(_) => return Err(err("the end must be a date".into())),
                };
                json!({ "date": { "start": date(start).map_err(err)?, "end": end } })
            }
            _ => {
                return Err(err(
                    "give a date (YYYY-MM-DD or RFC 3339), {start, end} or null".into(),
                ));
            }
        },
        K::Checkbox => match value {
            Value::Bool(b) => json!({ "checkbox": b }),
            Value::String(s) if s == "true" || s == "false" => json!({ "checkbox": s == "true" }),
            _ => return Err(err("give true or false".into())),
        },
        K::Url => json!({ "url": text(value)? }),
        K::Email => json!({ "email": text(value)? }),
        K::PhoneNumber => json!({ "phone_number": text(value)? }),
        K::People => {
            let users = list(value)?
                .iter()
                .take(100)
                .map(|person| {
                    dir.user_for_person(account, person)
                        .map(|id| json!({ "object": "user", "id": id }))
                        .ok_or_else(|| {
                            err(format!(
                                "person {person:?} has no Notion identity in account {account:?}"
                            ))
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            json!({ "people": users })
        }
        K::Relation { .. } => {
            let ids = list(value)?
                .iter()
                .take(100)
                .map(|id| {
                    let n = normalize_id(id);
                    if n.len() == 36 {
                        Ok(json!({ "id": n }))
                    } else {
                        Err(err(format!("{id:?} is not a Notion page id")))
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            json!({ "relation": ids })
        }
        other => {
            return Err(err(format!(
                "{} properties cannot be written",
                other.type_name()
            )));
        }
    })
}

/// The option named `name`: exactly, or else ignoring case.
fn option<'a>(options: &'a [SelectOption], name: &str) -> std::result::Result<&'a str, String> {
    let name = name.trim();
    options
        .iter()
        .find(|o| o.name == name)
        .or_else(|| options.iter().find(|o| o.name.eq_ignore_ascii_case(name)))
        .map(|o| o.name.as_str())
        .ok_or_else(|| {
            let names: Vec<&str> = options.iter().map(|o| o.name.as_str()).collect();
            format!("{name:?} is not an option; options: {}", names.join(", "))
        })
}

/// A date or date-time as Notion takes it.
fn date(s: &str) -> std::result::Result<String, String> {
    let s = s.trim();
    let ok = NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        || DateTime::parse_from_rfc3339(s).is_ok()
        || NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").is_ok()
        || NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").is_ok();
    if ok {
        Ok(s.to_owned())
    } else {
        Err(format!("{s:?} is not a date (YYYY-MM-DD or RFC 3339)"))
    }
}

/// The status group an option of `kind` belongs to.
pub(super) fn group_of<'a>(kind: &'a PropertyKind, option: &str) -> Option<&'a str> {
    let PropertyKind::Status { options, groups } = kind else {
        return None;
    };
    let id = options.iter().find(|o| o.name == option)?.id.as_ref()?;
    groups
        .iter()
        .find(|g| g.option_ids.contains(id))
        .map(|g| g.name.as_str())
}

/// The options of a select, multi-select or status property, each with
/// what `status` says it means.
pub(super) fn options(
    kind: &PropertyKind,
    status: impl Fn(&str) -> Option<TaskStatus>,
) -> Vec<StatusOption> {
    let options = match kind {
        PropertyKind::Select { options }
        | PropertyKind::MultiSelect { options }
        | PropertyKind::Status { options, .. } => options,
        _ => return Vec::new(),
    };
    options
        .iter()
        .map(|o| StatusOption {
            name: o.name.clone(),
            status: status(&o.name),
            group: group_of(kind, &o.name).map(str::to_owned),
            color: o.color.clone().filter(|c| c != "default"),
        })
        .collect()
}

/// Describes property `p`; `field` is the canonical field mapped to it.
pub(super) fn info(p: &PropertySchema, field: Option<&'static str>) -> PropertyInfo {
    PropertyInfo {
        name: p.name.clone(),
        kind: p.kind.type_name().to_owned(),
        field: field.map(str::to_owned),
        writable: field.is_none() && writable_kind(&p.kind),
        options: options(&p.kind, |_| None),
        pinned: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop(raw: Value) -> PropertySchema {
        PropertySchema {
            id: "x".into(),
            name: "P".into(),
            kind: PropertyKind::parse(&raw),
        }
    }

    fn enc(raw: Value, value: Value) -> Result<Value> {
        encode("work", &prop(raw), &value, &Directory::default())
    }

    #[test]
    fn encodes_values_by_type() {
        let date = json!({ "type": "date", "date": {} });
        assert_eq!(
            enc(date.clone(), json!("2026-11-12")).unwrap(),
            json!({ "date": { "start": "2026-11-12" } })
        );
        assert_eq!(
            enc(
                date.clone(),
                json!({ "start": "2026-11-12", "end": "2026-11-14" })
            )
            .unwrap(),
            json!({ "date": { "start": "2026-11-12", "end": "2026-11-14" } })
        );
        assert!(enc(date, json!("next week")).is_err());
        let multi = json!({ "type": "multi_select", "multi_select": { "options": [
            { "name": "UX" }, { "name": "Backend" } ] } });
        assert_eq!(
            enc(multi.clone(), json!(["ux", "Backend"])).unwrap(),
            json!({ "multi_select": [{ "name": "UX" }, { "name": "Backend" }] })
        );
        assert_eq!(
            enc(multi, Value::Null).unwrap(),
            json!({ "multi_select": [] })
        );
        let check = json!({ "type": "checkbox", "checkbox": {} });
        assert_eq!(
            enc(check.clone(), json!(true)).unwrap(),
            json!({ "checkbox": true })
        );
        assert!(enc(check, json!("yes")).is_err());
        let rel = json!({ "type": "relation", "relation": {} });
        assert_eq!(
            enc(rel.clone(), json!(["b0000000000040008000000000000a01"])).unwrap(),
            json!({ "relation": [{ "id": "b0000000-0000-4000-8000-000000000a01" }] })
        );
        assert!(enc(rel, json!(["not-an-id"])).is_err());
        let text = json!({ "type": "rich_text", "rich_text": {} });
        assert_eq!(
            enc(text.clone(), Value::Null).unwrap(),
            json!({ "rich_text": [] })
        );
        assert!(enc(json!({ "type": "people", "people": {} }), json!(["ghost"])).is_err());
    }
}
