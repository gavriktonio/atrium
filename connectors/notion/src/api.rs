//! Typed Notion API objects for version 2025-09-03.
//!
//! Only the fields lifehub uses are typed. Property values and schemas are
//! parsed by hand from JSON so that unknown or new property types never fail
//! a whole page; they become [`PropertyValue::Other`] / [`PropertyKind::Other`].

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// `{ "object": "list", "results": [...], "next_cursor": ..., "has_more": ... }`.
#[derive(Debug, Clone, Deserialize)]
pub struct ListResponse<T> {
    pub results: Vec<T>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

/// Error body: `{ "object": "error", "status", "code", "message" }`.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiErrorBody {
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub additional_data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Parent {
    DatabaseId {
        database_id: String,
    },
    /// A page in a data source. Responses carry both ids.
    DataSourceId {
        data_source_id: String,
        #[serde(default)]
        database_id: Option<String>,
    },
    PageId {
        page_id: String,
    },
    BlockId {
        block_id: String,
    },
    Workspace {
        #[serde(default)]
        workspace: bool,
    },
    #[serde(other)]
    Other,
}

impl Parent {
    pub fn page_id(&self) -> Option<&str> {
        match self {
            Parent::PageId { page_id } => Some(page_id),
            _ => None,
        }
    }

    pub fn data_source_id(&self) -> Option<&str> {
        match self {
            Parent::DataSourceId { data_source_id, .. } => Some(data_source_id),
            _ => None,
        }
    }
}

/// A rich text item. Only the rendered text is kept on read.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RichText {
    #[serde(default)]
    pub plain_text: String,
    #[serde(default)]
    pub href: Option<String>,
    /// `text`, `mention` or `equation`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

pub fn plain_text(items: &[RichText]) -> String {
    items.iter().map(|t| t.plain_text.as_str()).collect()
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `person` or `bot`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SelectOption {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StatusGroup {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub option_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DateValue {
    pub start: String,
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
}

impl DateValue {
    /// The calendar date of `start` (dates and datetimes both start `YYYY-MM-DD`).
    pub fn start_date(&self) -> Option<NaiveDate> {
        parse_date_prefix(&self.start)
    }

    /// `true` when `start` carries a time of day.
    pub fn has_time(&self) -> bool {
        self.start.len() > 10
    }

    pub fn is_range(&self) -> bool {
        self.end.is_some()
    }
}

pub(crate) fn parse_date_prefix(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// The value of a formula property.
#[derive(Debug, Clone, PartialEq)]
pub enum FormulaValue {
    String(Option<String>),
    Number(Option<f64>),
    Boolean(Option<bool>),
    Date(Option<DateValue>),
    Other(Value),
}

/// One property value on a page.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    Title(Vec<RichText>),
    RichText(Vec<RichText>),
    Number(Option<f64>),
    Select(Option<SelectOption>),
    MultiSelect(Vec<SelectOption>),
    Status(Option<SelectOption>),
    Date(Option<DateValue>),
    People(Vec<User>),
    Relation {
        ids: Vec<String>,
        has_more: bool,
    },
    Checkbox(bool),
    Url(Option<String>),
    Email(Option<String>),
    PhoneNumber(Option<String>),
    Files(Vec<String>),
    Formula(FormulaValue),
    Rollup(Value),
    CreatedTime(Option<DateTime<Utc>>),
    LastEditedTime(Option<DateTime<Utc>>),
    CreatedBy(Option<User>),
    LastEditedBy(Option<User>),
    UniqueId {
        prefix: Option<String>,
        number: Option<i64>,
    },
    /// A property type lifehub does not model (button, verification, place, ...).
    Other {
        kind: String,
        raw: Value,
    },
}

fn de<T: serde::de::DeserializeOwned + Default>(v: Option<&Value>) -> T {
    v.cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn de_opt<T: serde::de::DeserializeOwned>(v: Option<&Value>) -> Option<T> {
    v.filter(|v| !v.is_null())
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
}

impl PropertyValue {
    pub fn parse(raw: &Value) -> PropertyValue {
        let kind = raw.get("type").and_then(Value::as_str).unwrap_or_default();
        let body = raw.get(kind);
        match kind {
            "title" => PropertyValue::Title(de(body)),
            "rich_text" => PropertyValue::RichText(de(body)),
            "number" => PropertyValue::Number(body.and_then(Value::as_f64)),
            "select" => PropertyValue::Select(de_opt(body)),
            "multi_select" => PropertyValue::MultiSelect(de(body)),
            "status" => PropertyValue::Status(de_opt(body)),
            "date" => PropertyValue::Date(de_opt(body)),
            "people" => PropertyValue::People(de(body)),
            "relation" => PropertyValue::Relation {
                ids: body
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| r.get("id").and_then(Value::as_str))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                has_more: raw
                    .get("has_more")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            "checkbox" => PropertyValue::Checkbox(body.and_then(Value::as_bool).unwrap_or(false)),
            "url" => PropertyValue::Url(de_opt(body)),
            "email" => PropertyValue::Email(de_opt(body)),
            "phone_number" => PropertyValue::PhoneNumber(de_opt(body)),
            "files" => PropertyValue::Files(
                body.and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|f| f.get("name").and_then(Value::as_str))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            "formula" => {
                let f = body.cloned().unwrap_or(Value::Null);
                let ftype = f.get("type").and_then(Value::as_str).unwrap_or_default();
                let inner = f.get(ftype);
                PropertyValue::Formula(match ftype {
                    "string" => FormulaValue::String(de_opt(inner)),
                    "number" => FormulaValue::Number(inner.and_then(Value::as_f64)),
                    "boolean" => FormulaValue::Boolean(inner.and_then(Value::as_bool)),
                    "date" => FormulaValue::Date(de_opt(inner)),
                    _ => FormulaValue::Other(f),
                })
            }
            "rollup" => PropertyValue::Rollup(body.cloned().unwrap_or(Value::Null)),
            "created_time" => PropertyValue::CreatedTime(de_opt(body)),
            "last_edited_time" => PropertyValue::LastEditedTime(de_opt(body)),
            "created_by" => PropertyValue::CreatedBy(de_opt(body)),
            "last_edited_by" => PropertyValue::LastEditedBy(de_opt(body)),
            "unique_id" => PropertyValue::UniqueId {
                prefix: body.and_then(|b| de_opt(b.get("prefix"))),
                number: body.and_then(|b| b.get("number")).and_then(Value::as_i64),
            },
            other => PropertyValue::Other {
                kind: other.to_owned(),
                raw: raw.clone(),
            },
        }
    }

    /// `true` when [`PropertyValue::simplify`] drops information: links,
    /// mentions or equations in text, file URLs, a date's time zone, or a
    /// type lifehub does not model.
    pub fn is_lossy(&self) -> bool {
        match self {
            PropertyValue::Title(t) | PropertyValue::RichText(t) => t
                .iter()
                .any(|r| r.href.is_some() || r.kind.as_deref().is_some_and(|k| k != "text")),
            PropertyValue::Files(names) => !names.is_empty(),
            PropertyValue::Date(Some(d)) | PropertyValue::Formula(FormulaValue::Date(Some(d))) => {
                d.time_zone.is_some()
            }
            PropertyValue::Formula(FormulaValue::Other(_)) | PropertyValue::Other { .. } => true,
            _ => false,
        }
    }

    /// A compact JSON form for `Task::extra` and the dev CLI: strings for
    /// text and options, arrays for multi-values, ids for people/relations.
    pub fn simplify(&self) -> Value {
        use PropertyValue as P;
        fn opt<T: Serialize>(v: &Option<T>) -> Value {
            serde_json::to_value(v).unwrap_or(Value::Null)
        }
        fn date(d: &Option<DateValue>) -> Value {
            match d {
                None => Value::Null,
                Some(d) if d.end.is_none() => Value::String(d.start.clone()),
                Some(d) => serde_json::json!({ "start": d.start, "end": d.end }),
            }
        }
        match self {
            P::Title(t) | P::RichText(t) => Value::String(plain_text(t)),
            P::Number(n) => opt(n),
            P::Select(o) | P::Status(o) => opt(&o.as_ref().map(|o| &o.name)),
            P::MultiSelect(os) => os.iter().map(|o| Value::String(o.name.clone())).collect(),
            P::Date(d) => date(d),
            P::People(us) => us.iter().map(|u| Value::String(u.id.clone())).collect(),
            P::Relation { ids, .. } => ids.iter().cloned().map(Value::String).collect(),
            P::Checkbox(b) => Value::Bool(*b),
            P::Url(s) | P::Email(s) | P::PhoneNumber(s) => opt(s),
            P::Files(names) => names.iter().cloned().map(Value::String).collect(),
            P::Formula(f) => match f {
                FormulaValue::String(s) => opt(s),
                FormulaValue::Number(n) => opt(n),
                FormulaValue::Boolean(b) => opt(b),
                FormulaValue::Date(d) => date(d),
                FormulaValue::Other(v) => v.clone(),
            },
            P::Rollup(v) => {
                let t = v.get("type").and_then(Value::as_str).unwrap_or_default();
                v.get(t).cloned().unwrap_or(Value::Null)
            }
            P::CreatedTime(t) | P::LastEditedTime(t) => opt(t),
            P::CreatedBy(u) | P::LastEditedBy(u) => opt(&u.as_ref().map(|u| &u.id)),
            P::UniqueId { prefix, number } => match (prefix, number) {
                (_, None) => Value::Null,
                (Some(p), Some(n)) => Value::String(format!("{p}-{n}")),
                (None, Some(n)) => Value::from(*n),
            },
            P::Other { raw, kind } => raw.get(kind).cloned().unwrap_or(Value::Null),
        }
    }
}

/// Page objects cap people at 25 entries (without a flag) and relations at
/// 25 references (with `has_more`).
pub const PAGE_REFERENCE_LIMIT: usize = 25;

#[derive(Deserialize)]
struct RawPage {
    id: String,
    created_time: DateTime<Utc>,
    last_edited_time: DateTime<Utc>,
    #[serde(default)]
    in_trash: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    url: Option<String>,
    parent: Parent,
    #[serde(default)]
    properties: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(from = "RawPage")]
pub struct Page {
    pub id: String,
    pub created_time: DateTime<Utc>,
    pub last_edited_time: DateTime<Utc>,
    pub in_trash: bool,
    /// Pre-2025 name for `in_trash`; still sent by some responses.
    pub archived: bool,
    pub url: Option<String>,
    pub parent: Parent,
    pub properties: BTreeMap<String, PropertyValue>,
    /// Each property exactly as Notion sent it, for lossless `extra` values.
    pub raw_properties: BTreeMap<String, Value>,
    /// Property name → property id (URL-encoded, as the API returns it).
    pub property_ids: BTreeMap<String, String>,
    /// Properties whose values the page object may have cut short.
    pub truncated: Vec<String>,
}

impl From<RawPage> for Page {
    fn from(r: RawPage) -> Self {
        let mut page = Page {
            id: r.id,
            created_time: r.created_time,
            last_edited_time: r.last_edited_time,
            in_trash: r.in_trash,
            archived: r.archived,
            url: r.url,
            parent: r.parent,
            properties: BTreeMap::new(),
            raw_properties: BTreeMap::new(),
            property_ids: BTreeMap::new(),
            truncated: Vec::new(),
        };
        for (name, raw) in r.properties {
            if let Some(id) = raw.get("id").and_then(Value::as_str) {
                page.property_ids.insert(name.clone(), id.to_owned());
            }
            page.set_property(&name, raw);
        }
        page
    }
}

impl Page {
    /// Replaces one property value (parsed and raw) and recomputes whether
    /// it may be truncated.
    pub fn set_property(&mut self, name: &str, raw: Value) {
        let value = PropertyValue::parse(&raw);
        let truncated = match &value {
            PropertyValue::Relation { has_more, .. } => *has_more,
            PropertyValue::People(users) => users.len() >= PAGE_REFERENCE_LIMIT,
            _ => false,
        };
        self.truncated.retain(|n| n != name);
        if truncated {
            self.truncated.push(name.to_owned());
        }
        self.properties.insert(name.to_owned(), value);
        self.raw_properties.insert(name.to_owned(), raw);
    }

    pub fn is_trashed(&self) -> bool {
        self.in_trash || self.archived
    }

    /// The page title (the value of its `title` property).
    pub fn title(&self) -> String {
        self.properties
            .values()
            .find_map(|p| match p {
                PropertyValue::Title(t) => Some(plain_text(t)),
                _ => None,
            })
            .unwrap_or_default()
    }
}

/// Schema of one property in a data source.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyKind {
    Title,
    RichText,
    Number,
    Select {
        options: Vec<SelectOption>,
    },
    MultiSelect {
        options: Vec<SelectOption>,
    },
    Status {
        options: Vec<SelectOption>,
        groups: Vec<StatusGroup>,
    },
    Date,
    People,
    Files,
    Checkbox,
    Url,
    Email,
    PhoneNumber,
    Formula {
        expression: Option<String>,
    },
    Relation {
        data_source_id: Option<String>,
        database_id: Option<String>,
    },
    Rollup,
    CreatedTime,
    CreatedBy,
    LastEditedTime,
    LastEditedBy,
    UniqueId {
        prefix: Option<String>,
    },
    Other(String),
}

impl PropertyKind {
    pub fn parse(raw: &Value) -> PropertyKind {
        let kind = raw.get("type").and_then(Value::as_str).unwrap_or_default();
        let body = raw.get(kind);
        let field = |name: &str| body.and_then(|b| b.get(name));
        match kind {
            "title" => PropertyKind::Title,
            "rich_text" => PropertyKind::RichText,
            "number" => PropertyKind::Number,
            "select" => PropertyKind::Select {
                options: de(field("options")),
            },
            "multi_select" => PropertyKind::MultiSelect {
                options: de(field("options")),
            },
            "status" => PropertyKind::Status {
                options: de(field("options")),
                groups: de(field("groups")),
            },
            "date" => PropertyKind::Date,
            "people" => PropertyKind::People,
            "files" => PropertyKind::Files,
            "checkbox" => PropertyKind::Checkbox,
            "url" => PropertyKind::Url,
            "email" => PropertyKind::Email,
            "phone_number" => PropertyKind::PhoneNumber,
            "formula" => PropertyKind::Formula {
                expression: de_opt(field("expression")),
            },
            "relation" => PropertyKind::Relation {
                data_source_id: de_opt(field("data_source_id")),
                database_id: de_opt(field("database_id")),
            },
            "rollup" => PropertyKind::Rollup,
            "created_time" => PropertyKind::CreatedTime,
            "created_by" => PropertyKind::CreatedBy,
            "last_edited_time" => PropertyKind::LastEditedTime,
            "last_edited_by" => PropertyKind::LastEditedBy,
            "unique_id" => PropertyKind::UniqueId {
                prefix: de_opt(field("prefix")),
            },
            other => PropertyKind::Other(other.to_owned()),
        }
    }

    /// The Notion type name, e.g. `multi_select`.
    pub fn type_name(&self) -> &str {
        match self {
            PropertyKind::Title => "title",
            PropertyKind::RichText => "rich_text",
            PropertyKind::Number => "number",
            PropertyKind::Select { .. } => "select",
            PropertyKind::MultiSelect { .. } => "multi_select",
            PropertyKind::Status { .. } => "status",
            PropertyKind::Date => "date",
            PropertyKind::People => "people",
            PropertyKind::Files => "files",
            PropertyKind::Checkbox => "checkbox",
            PropertyKind::Url => "url",
            PropertyKind::Email => "email",
            PropertyKind::PhoneNumber => "phone_number",
            PropertyKind::Formula { .. } => "formula",
            PropertyKind::Relation { .. } => "relation",
            PropertyKind::Rollup => "rollup",
            PropertyKind::CreatedTime => "created_time",
            PropertyKind::CreatedBy => "created_by",
            PropertyKind::LastEditedTime => "last_edited_time",
            PropertyKind::LastEditedBy => "last_edited_by",
            PropertyKind::UniqueId { .. } => "unique_id",
            PropertyKind::Other(name) => name,
        }
    }

    /// Option names in schema order, for select, multi-select and status.
    pub fn option_names(&self) -> Vec<&str> {
        match self {
            PropertyKind::Select { options }
            | PropertyKind::MultiSelect { options }
            | PropertyKind::Status { options, .. } => {
                options.iter().map(|o| o.name.as_str()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Computed or system properties that the API cannot write.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            PropertyKind::Formula { .. }
                | PropertyKind::Rollup
                | PropertyKind::CreatedTime
                | PropertyKind::CreatedBy
                | PropertyKind::LastEditedTime
                | PropertyKind::LastEditedBy
                | PropertyKind::UniqueId { .. }
                | PropertyKind::Other(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertySchema {
    pub id: String,
    pub name: String,
    pub kind: PropertyKind,
}

fn schema_from_map<'de, D>(d: D) -> Result<BTreeMap<String, PropertySchema>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = BTreeMap::<String, Value>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .map(|(key, v)| {
            let schema = PropertySchema {
                id: v
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                name: v
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&key)
                    .to_owned(),
                kind: PropertyKind::parse(&v),
            };
            (key, schema)
        })
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
pub struct DataSource {
    pub id: String,
    #[serde(default)]
    pub title: Vec<RichText>,
    pub parent: Parent,
    /// The parent of the containing database (e.g. the project page).
    #[serde(default)]
    pub database_parent: Option<Parent>,
    #[serde(default, deserialize_with = "schema_from_map")]
    pub properties: BTreeMap<String, PropertySchema>,
    #[serde(default)]
    pub in_trash: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub last_edited_time: Option<DateTime<Utc>>,
}

impl DataSource {
    pub fn name(&self) -> String {
        plain_text(&self.title)
    }

    pub fn database_id(&self) -> Option<&str> {
        match &self.parent {
            Parent::DatabaseId { database_id } => Some(database_id),
            Parent::DataSourceId { database_id, .. } => database_id.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DataSourceRef {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Database {
    pub id: String,
    #[serde(default)]
    pub title: Vec<RichText>,
    pub parent: Parent,
    #[serde(default)]
    pub data_sources: Vec<DataSourceRef>,
    #[serde(default)]
    pub is_inline: bool,
    #[serde(default)]
    pub in_trash: bool,
    #[serde(default)]
    pub url: Option<String>,
}

impl Database {
    pub fn name(&self) -> String {
        plain_text(&self.title)
    }
}

/// A block, typed only as far as discovery and body search need.
#[derive(Debug, Clone, Deserialize)]
pub struct Block {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub has_children: bool,
    #[serde(default)]
    pub parent: Option<Parent>,
    #[serde(flatten)]
    pub rest: BTreeMap<String, Value>,
}

impl Block {
    /// Title of a `child_page` or `child_database` block.
    pub fn child_title(&self) -> Option<&str> {
        self.rest
            .get(&self.kind)
            .and_then(|b| b.get("title"))
            .and_then(Value::as_str)
    }

    /// Plain text of a text block (paragraph, heading, list item, ...).
    pub fn text(&self) -> String {
        let items: Vec<RichText> = de(self.rest.get(&self.kind).and_then(|b| b.get("rich_text")));
        plain_text(&items)
    }
}

/// An item returned by search or a data source query.
#[derive(Debug, Clone)]
pub enum SearchResult {
    Page(Box<Page>),
    DataSource(Box<DataSource>),
}

impl SearchResult {
    pub fn parse(v: Value) -> Option<SearchResult> {
        match v.get("object").and_then(Value::as_str) {
            Some("page") => serde_json::from_value(v)
                .ok()
                .map(|p| SearchResult::Page(Box::new(p))),
            Some("data_source") => serde_json::from_value(v)
                .ok()
                .map(|d| SearchResult::DataSource(Box::new(d))),
            _ => None,
        }
    }
}

/// Builders for property values sent to the API.
pub mod write {
    use serde_json::{Value, json};

    /// Notion caps one text item at 2000 characters.
    pub const MAX_TEXT: usize = 2000;

    pub fn rich_text(text: &str) -> Value {
        if text.is_empty() {
            return json!([]);
        }
        let chars: Vec<char> = text.chars().collect();
        chars
            .chunks(MAX_TEXT)
            .take(100)
            .map(|c| json!({ "type": "text", "text": { "content": c.iter().collect::<String>() } }))
            .collect()
    }

    pub fn paragraph(text: &str) -> Value {
        json!({ "object": "block", "type": "paragraph", "paragraph": { "rich_text": rich_text(text) } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_page_fixture() {
        let page: Page =
            serde_json::from_str(include_str!("../tests/fixtures/page_task.json")).unwrap();
        assert_eq!(page.title(), "Write quarterly report");
        assert!(matches!(page.parent, Parent::DataSourceId { .. }));
        match &page.properties["Stage"] {
            PropertyValue::Status(Some(o)) => assert_eq!(o.name, "Doing"),
            other => panic!("{other:?}"),
        }
        match &page.properties["Deadline"] {
            PropertyValue::Date(Some(d)) => {
                assert_eq!(d.start_date(), NaiveDate::from_ymd_opt(2026, 11, 20));
                assert!(!d.has_time());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(page.properties["Ticket"].simplify(), json!("TSK-42"));
        assert_eq!(page.properties["Estimate"].simplify(), json!(3.0));
    }

    #[test]
    fn unknown_property_types_do_not_fail() {
        let v = PropertyValue::parse(&json!({ "id": "x", "type": "button", "button": {} }));
        assert!(matches!(v, PropertyValue::Other { ref kind, .. } if kind == "button"));
        let k = PropertyKind::parse(&json!({ "id": "x", "type": "place", "place": {} }));
        assert_eq!(k.type_name(), "place");
        assert!(k.is_read_only());
    }

    #[test]
    fn parses_data_source_schema() {
        let ds: DataSource =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        assert_eq!(ds.name(), "Tasks");
        assert_eq!(
            ds.database_id(),
            Some("db000000-0000-4000-8000-000000000001")
        );
        assert_eq!(
            ds.properties["Stage"].kind.option_names(),
            ["Backlog", "Doing", "Blocked", "Done ✅", "Archived"]
        );
        assert!(matches!(
            ds.properties["Project"].kind,
            PropertyKind::Relation { .. }
        ));
    }

    #[test]
    fn rich_text_is_chunked() {
        let long = "a".repeat(4500);
        let v = write::rich_text(&long);
        assert_eq!(v.as_array().unwrap().len(), 3);
        assert_eq!(write::rich_text(""), json!([]));
    }

    #[test]
    fn simplify_formula_and_rollup() {
        let f = PropertyValue::parse(
            &json!({ "type": "formula", "formula": { "type": "string", "string": "late" } }),
        );
        assert_eq!(f.simplify(), json!("late"));
        let r = PropertyValue::parse(
            &json!({ "type": "rollup", "rollup": { "type": "number", "number": 2, "function": "count" } }),
        );
        assert_eq!(r.simplify(), json!(2));
    }
}
