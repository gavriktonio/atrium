//! Document structure (ADR 0040): a document's source, breadcrumb path,
//! parent, kind, database and properties, kept in `kb_document_meta` and
//! `kb_properties` so they can be filtered and listed, plus the body so a
//! document can be read back whole.
//!
//! A source sets them through well-known keys of [`Document::metadata`]
//! ([`keys`]); [`DocMeta::from_metadata`] reads them back. Everything else
//! in the metadata is stored as before.

use std::collections::BTreeMap;

use atrium_core::context::Document;
use chrono::{DateTime, Utc};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::store_err;

/// Metadata keys with a meaning to the knowledge base.
pub mod keys {
    pub const ACCOUNT: &str = "account";
    pub const PAGE_ID: &str = "page_id";
    pub const SOURCE_ID: &str = "source_id";
    pub const SOURCE_NAME: &str = "source_name";
    /// `page` or `row`.
    pub const KIND: &str = "kind";
    pub const PARENT_ID: &str = "parent_id";
    /// Array of titles from the source's root down to the document.
    pub const PATH: &str = "path";
    pub const DATABASE_ID: &str = "database_id";
    pub const DATABASE_NAME: &str = "database_name";
    /// Object: property name → string or array of strings.
    pub const PROPERTIES: &str = "properties";
}

/// Separator of `path_key` segments.
const KEY_SEP: char = '\u{1f}';
/// Longest property header put in front of every chunk.
const MAX_CONTEXT: usize = 600;
/// Longest single property value in the header.
const MAX_HEADER_VALUE: usize = 120;

/// A document's structure. Every field is optional: documents that are not
/// from a knowledge source (Markdown folders, older documents) leave them
/// empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DocMeta {
    pub account: Option<String>,
    pub page_id: Option<String>,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub kind: Option<String>,
    pub parent_id: Option<String>,
    pub path: Vec<String>,
    pub database_id: Option<String>,
    pub database_name: Option<String>,
    /// Property name → values, in the order given.
    pub properties: BTreeMap<String, Vec<String>>,
}

fn string(m: &Map<String, Value>, key: &str) -> Option<String> {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                Value::Bool(b) => Some(if *b { "Yes" } else { "No" }.to_owned()),
                _ => None,
            })
            .collect(),
        Value::Number(n) => vec![n.to_string()],
        Value::Bool(b) => vec![if *b { "Yes" } else { "No" }.to_owned()],
        _ => Vec::new(),
    }
    .into_iter()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
    .collect()
}

impl DocMeta {
    pub fn from_metadata(m: &Map<String, Value>) -> Self {
        Self {
            account: string(m, keys::ACCOUNT),
            page_id: string(m, keys::PAGE_ID),
            source_id: string(m, keys::SOURCE_ID),
            source_name: string(m, keys::SOURCE_NAME),
            kind: string(m, keys::KIND),
            parent_id: string(m, keys::PARENT_ID),
            path: m.get(keys::PATH).map(strings).unwrap_or_default(),
            database_id: string(m, keys::DATABASE_ID),
            database_name: string(m, keys::DATABASE_NAME),
            properties: m
                .get(keys::PROPERTIES)
                .and_then(Value::as_object)
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| (k.clone(), strings(v)))
                        .filter(|(_, v)| !v.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Writes the fields into `m` under [`keys`] (unset ones are removed).
    pub fn write_to(&self, m: &mut Map<String, Value>) {
        let mut set = |k: &str, v: &Option<String>| match v {
            Some(v) => {
                m.insert(k.into(), Value::from(v.clone()));
            }
            None => {
                m.remove(k);
            }
        };
        set(keys::ACCOUNT, &self.account);
        set(keys::PAGE_ID, &self.page_id);
        set(keys::SOURCE_ID, &self.source_id);
        set(keys::SOURCE_NAME, &self.source_name);
        set(keys::KIND, &self.kind);
        set(keys::PARENT_ID, &self.parent_id);
        set(keys::DATABASE_ID, &self.database_id);
        set(keys::DATABASE_NAME, &self.database_name);
        if self.path.is_empty() {
            m.remove(keys::PATH);
        } else {
            m.insert(keys::PATH.into(), Value::from(self.path.clone()));
        }
        if self.properties.is_empty() {
            m.remove(keys::PROPERTIES);
        } else {
            let props: Map<String, Value> = self
                .properties
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(v.clone())))
                .collect();
            m.insert(keys::PROPERTIES.into(), Value::Object(props));
        }
    }

    /// The path and a compact property header, put in front of every chunk
    /// for embedding and keyword search: `Wiki > Infra` then
    /// `Status: Accepted · Tags: hosting, vps`. The document's own title
    /// (the path's last segment) is left out: it is indexed already.
    pub fn context(&self, title: &str) -> String {
        let mut ancestors: &[String] = &self.path;
        if ancestors.last().is_some_and(|t| t.trim() == title.trim()) {
            ancestors = &ancestors[..ancestors.len() - 1];
        }
        let mut lines = Vec::new();
        if !ancestors.is_empty() {
            lines.push(ancestors.join(" > "));
        }
        let header: Vec<String> = self
            .properties
            .iter()
            .map(|(k, v)| {
                let v: String = v.join(", ").chars().take(MAX_HEADER_VALUE).collect();
                format!("{k}: {v}")
            })
            .collect();
        if !header.is_empty() {
            lines.push(header.join(" · "));
        }
        let mut out = lines.join("\n");
        if out.chars().count() > MAX_CONTEXT {
            out = out.chars().take(MAX_CONTEXT).collect();
        }
        out
    }
}

/// `path` lower-cased and joined for prefix matching.
pub fn path_key(path: &[String]) -> String {
    let segs: Vec<String> = path.iter().map(|s| s.trim().to_lowercase()).collect();
    segs.join(&KEY_SEP.to_string())
}

/// Splits `Wiki > Infra` (or `Wiki / Infra`) into segments.
pub fn parse_path(prefix: &str) -> Vec<String> {
    let sep = if prefix.contains('>') { '>' } else { '/' };
    prefix
        .split(sep)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A property value as compared by filters: lower-cased, and checkbox
/// spellings folded to `yes`/`no`.
pub fn value_key(v: &str) -> String {
    let v = v.trim().to_lowercase();
    match v.as_str() {
        "true" | "checked" | "yes" => "yes".into(),
        "false" | "unchecked" | "no" => "no".into(),
        _ => v,
    }
}

/// Writes a document's structure and body, replacing what was there.
pub(crate) fn store(
    conn: &Connection,
    doc: &Document,
    meta: &DocMeta,
    context: &str,
) -> crate::Result<()> {
    let path = serde_json::to_string(&meta.path).map_err(store_err)?;
    conn.execute(
        "INSERT INTO kb_document_meta (document_id, account, page_id, source_id, source_name, kind,
             parent_id, path, path_key, database_id, database_name, context, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(document_id) DO UPDATE SET account = ?2, page_id = ?3, source_id = ?4,
             source_name = ?5, kind = ?6, parent_id = ?7, path = ?8, path_key = ?9,
             database_id = ?10, database_name = ?11, context = ?12, body = ?13",
        params![
            doc.id,
            meta.account,
            meta.page_id,
            meta.source_id,
            meta.source_name,
            meta.kind,
            meta.parent_id,
            path,
            path_key(&meta.path),
            meta.database_id,
            meta.database_name,
            context,
            doc.body
        ],
    )
    .map_err(store_err)?;
    conn.execute(
        "DELETE FROM kb_properties WHERE document_id = ?1",
        [&doc.id],
    )
    .map_err(store_err)?;
    let mut ord = 0i64;
    for (name, values) in &meta.properties {
        for v in values {
            conn.execute(
                "INSERT INTO kb_properties (document_id, ord, name, name_key, value, value_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    doc.id,
                    ord,
                    name,
                    name.trim().to_lowercase(),
                    v,
                    value_key(v)
                ],
            )
            .map_err(store_err)?;
            ord += 1;
        }
    }
    Ok(())
}

pub(crate) fn remove(conn: &Connection, id: &str) -> crate::Result<()> {
    conn.execute("DELETE FROM kb_document_meta WHERE document_id = ?1", [id])
        .map_err(store_err)?;
    conn.execute("DELETE FROM kb_properties WHERE document_id = ?1", [id])
        .map_err(store_err)?;
    Ok(())
}

/// Which documents a search or listing covers. Empty fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct DocFilter {
    pub project: Option<String>,
    /// Leave out documents of these projects (archived ones).
    pub exclude_projects: Vec<String>,
    /// Document sources (`kb_documents.source`), e.g. `notion`.
    pub sources: Vec<String>,
    /// Only documents whose account is listed; `Some(vec![])` matches
    /// nothing and documents without an account match only `None`.
    pub accounts: Option<Vec<String>>,
    /// Knowledge sources (`source_id`).
    pub source_ids: Vec<String>,
    /// Path segments the document's path starts with (whole segments,
    /// any case).
    pub path_prefix: Vec<String>,
    /// Property equality, any case; all must hold. A multi-value property
    /// matches when any of its values does.
    pub properties: Vec<(String, String)>,
    /// `Some(None)`: top-level documents of their source only.
    pub parent: Option<Option<String>>,
    /// `page` or `row`.
    pub kind: Option<String>,
    pub database_id: Option<String>,
}

impl DocFilter {
    /// SQL conditions over `kb_documents d`, each starting with ` AND `,
    /// and their parameters.
    pub(crate) fn sql(&self) -> (String, Vec<Sql>) {
        let mut sql = String::new();
        let mut params: Vec<Sql> = Vec::new();
        let list = |n: usize| vec!["?"; n].join(", ");
        if let Some(p) = &self.project {
            sql.push_str(" AND d.project = ?");
            params.push(p.clone().into());
        }
        if !self.exclude_projects.is_empty() {
            sql.push_str(&format!(
                " AND (d.project IS NULL OR d.project NOT IN ({}))",
                list(self.exclude_projects.len())
            ));
            params.extend(self.exclude_projects.iter().cloned().map(Sql::from));
        }
        if !self.sources.is_empty() {
            sql.push_str(&format!(" AND d.source IN ({})", list(self.sources.len())));
            params.extend(self.sources.iter().cloned().map(Sql::from));
        }
        if let Some(accounts) = &self.accounts {
            if accounts.is_empty() {
                sql.push_str(" AND 0");
            } else {
                sql.push_str(&format!(
                    " AND json_extract(d.metadata, '$.account') IN ({})",
                    list(accounts.len())
                ));
                params.extend(accounts.iter().cloned().map(Sql::from));
            }
        }
        let mut meta = String::new();
        if !self.source_ids.is_empty() {
            meta.push_str(&format!(
                " AND m.source_id IN ({})",
                list(self.source_ids.len())
            ));
            params.extend(self.source_ids.iter().cloned().map(Sql::from));
        }
        if !self.path_prefix.is_empty() {
            let key = path_key(&self.path_prefix);
            meta.push_str(" AND (m.path_key = ? OR substr(m.path_key, 1, ?) = ?)");
            let with_sep = format!("{key}{KEY_SEP}");
            params.push(key.into());
            params.push((with_sep.chars().count() as i64).into());
            params.push(with_sep.into());
        }
        match &self.parent {
            Some(Some(p)) => {
                meta.push_str(" AND m.parent_id = ?");
                params.push(p.clone().into());
            }
            Some(None) => meta.push_str(" AND m.parent_id IS NULL"),
            None => {}
        }
        if let Some(k) = &self.kind {
            meta.push_str(" AND m.kind = ?");
            params.push(k.clone().into());
        }
        if let Some(db) = &self.database_id {
            meta.push_str(" AND m.database_id = ?");
            params.push(db.clone().into());
        }
        for (name, value) in &self.properties {
            meta.push_str(
                " AND EXISTS (SELECT 1 FROM kb_properties p WHERE p.document_id = m.document_id
                     AND p.name_key = ? AND p.value_key = ?)",
            );
            params.push(name.trim().to_lowercase().into());
            params.push(value_key(value).into());
        }
        if !meta.is_empty() {
            sql.push_str(&format!(
                " AND d.id IN (SELECT m.document_id FROM kb_document_meta m WHERE 1{meta})"
            ));
        }
        (sql, params)
    }
}

/// A stored document, as listed or read back.
#[derive(Debug, Clone, Serialize)]
pub struct StoredDocument {
    pub id: String,
    pub source: String,
    pub title: String,
    pub url: Option<String>,
    pub project: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub meta: DocMeta,
    /// The whole body; `None` in listings, or for documents indexed
    /// before bodies were kept.
    pub body: Option<String>,
}

pub(crate) const DOC_COLUMNS: &str =
    "d.id, d.source, d.title, d.url, d.project, d.updated_at, d.metadata";

pub(crate) fn doc_from_row(r: &Row<'_>) -> rusqlite::Result<StoredDocument> {
    let metadata: String = r.get(6)?;
    let metadata: Map<String, Value> = serde_json::from_str(&metadata).unwrap_or_default();
    let updated: String = r.get(5)?;
    Ok(StoredDocument {
        id: r.get(0)?,
        source: r.get(1)?,
        title: r.get(2)?,
        url: r.get(3)?,
        project: r.get(4)?,
        updated_at: DateTime::parse_from_rfc3339(&updated)
            .ok()
            .map(|d| d.with_timezone(&Utc)),
        meta: DocMeta::from_metadata(&metadata),
        body: None,
    })
}

pub(crate) fn get(conn: &Connection, id: &str) -> crate::Result<Option<StoredDocument>> {
    let doc = conn
        .query_row(
            &format!(
                "SELECT {DOC_COLUMNS}, m.body FROM kb_documents d
                 LEFT JOIN kb_document_meta m ON m.document_id = d.id WHERE d.id = ?1"
            ),
            [id],
            |r| {
                let mut d = doc_from_row(r)?;
                d.body = r.get(7)?;
                Ok(d)
            },
        )
        .optional()
        .map_err(store_err)?;
    Ok(doc)
}

/// One page of a listing.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Listing {
    pub documents: Vec<StoredDocument>,
    /// Documents matching the filter in all.
    pub total: usize,
}

pub(crate) fn list(
    conn: &Connection,
    filter: &DocFilter,
    offset: usize,
    limit: usize,
) -> crate::Result<Listing> {
    let (cond, params) = filter.sql();
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM kb_documents d WHERE 1{cond}"),
            rusqlite::params_from_iter(params.iter()),
            |r| r.get(0),
        )
        .map_err(store_err)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {DOC_COLUMNS} FROM kb_documents d
             LEFT JOIN kb_document_meta m ON m.document_id = d.id
             WHERE 1{cond}
             ORDER BY COALESCE(m.source_name, ''), COALESCE(m.path_key, ''), lower(d.title), d.id
             LIMIT {limit} OFFSET {offset}"
        ))
        .map_err(store_err)?;
    let documents = stmt
        .query_map(rusqlite::params_from_iter(params.iter()), doc_from_row)
        .map_err(store_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(store_err)?;
    Ok(Listing {
        documents,
        total: total as usize,
    })
}

/// The section of `body` under the heading `heading` (its text, or a path
/// such as `Plan > Risks`, any case), up to the next heading of the same or
/// a higher level. Headings inside code fences do not count.
pub fn section(body: &str, heading: &str) -> Option<String> {
    let wanted: Vec<String> = parse_path(heading)
        .into_iter()
        .map(|s| s.to_lowercase())
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut in_fence = false;
    let mut start: Option<(usize, usize)> = None; // (level, byte offset)
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let t = line.trim_end_matches(['\n', '\r']);
        if t.trim_start().starts_with("```") || t.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
        }
        let level = t.chars().take_while(|c| *c == '#').count();
        let is_heading = !in_fence
            && (1..=6).contains(&level)
            && (t[level..].starts_with(' ') || t.len() == level);
        if is_heading {
            let title = t[level..].trim().to_lowercase();
            if let Some((l, s)) = start
                && level <= l
            {
                return Some(body[s..offset].trim_end().to_owned());
            }
            stack.retain(|(l, _)| *l < level);
            stack.push((level, title));
            if start.is_none() {
                let titles: Vec<&str> = stack.iter().map(|(_, t)| t.as_str()).collect();
                if titles.ends_with(&wanted.iter().map(String::as_str).collect::<Vec<_>>()) {
                    start = Some((level, offset));
                }
            }
        }
        offset += line.len();
    }
    start.map(|(_, s)| body[s..].trim_end().to_owned())
}
