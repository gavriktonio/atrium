//! Knowledge base: implements [`atrium_core::context::KnowledgeBase`] with
//! SQLite FTS5 + sqlite-vec hybrid search over chunked documents.
//!
//! - Any source pushes documents through the [`KnowledgeBase`] trait
//!   (`upsert` / `delete`); [`ingest`] has a Markdown-folder helper.
//! - Documents are chunked ([`chunk`]); each chunk goes into FTS5 and, once
//!   embedded, into a vec0 table for the current embedding space.
//! - Embeddings are cached by `(space, content hash)`, so re-upserting a
//!   document only embeds chunks whose text changed. If the embedder is
//!   unreachable (the Mac is asleep), chunks are still keyword-searchable
//!   and [`Kb::backfill_embeddings`] embeds them later.
//! - Switching embedding model creates a new space with its own vec0 table;
//!   backfill re-embeds everything into it (ADR 0008).
//! - Search fuses FTS5 (bm25) and vector (cosine) rankings with reciprocal
//!   rank fusion and returns the best chunk per document.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use atrium_ai::Embedder;
use atrium_core::context::{Document, KnowledgeBase, SearchHit, SearchQuery};
use atrium_core::{Error, Result};
use atrium_store::{Db, Migration};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use sha2::{Digest, Sha256};

pub mod chunk;
pub mod ingest;
pub mod meta;
mod vec;

pub use chunk::{Chunk, ChunkConfig, chunk_markdown};
pub use meta::{DocFilter, DocMeta, Listing, StoredDocument};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "kb/0001_init",
        sql: include_str!("../migrations/0001_init.sql"),
    },
    Migration {
        name: "kb/0002_document_meta",
        sql: include_str!("../migrations/0002_document_meta.sql"),
    },
];

/// Reciprocal rank fusion constant.
const RRF_K: f32 = 60.0;
/// Vector hits farther than this (cosine distance, 0–2) are noise.
const MAX_VECTOR_DISTANCE: f64 = 0.9;
/// Candidates fetched from each ranking before fusion, per requested hit.
const CANDIDATES_PER_HIT: usize = 5;

fn store_err(e: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Other(Box::new(e))
}

fn hex_sha256(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn vector_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// The text that is embedded for a chunk (and hashed to detect changes).
#[cfg(test)]
fn embed_text(title: &str, heading: &str, text: &str) -> String {
    embed_text_with(title, heading, "", text)
}

/// [`embed_text`] with the document's context (path and property header,
/// [`DocMeta::context`]) after the title line. Without a context the text
/// is what it always was, so cached vectors stay valid.
fn embed_text_with(title: &str, heading: &str, context: &str, text: &str) -> String {
    let head = if heading.is_empty() || heading == title {
        title.to_owned()
    } else {
        format!("{title} — {heading}")
    };
    if context.is_empty() {
        format!("{head}\n\n{text}")
    } else {
        format!("{head}\n{context}\n\n{text}")
    }
}

/// What goes into the FTS `heading` column: the chunk's heading and the
/// document's context, so paths and properties are keyword-searchable.
fn fts_heading(heading: &str, context: &str) -> String {
    if context.is_empty() {
        heading.to_owned()
    } else {
        format!("{heading}\n{context}")
    }
}

/// The current embedding space and its vec0 table.
#[derive(Clone)]
struct Space {
    embedder: Arc<dyn Embedder>,
    table: String,
}

#[derive(Clone)]
pub struct Kb {
    db: Db,
    space: Option<Space>,
    chunking: ChunkConfig,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub documents: usize,
    pub chunks: usize,
    /// Chunks with a vector in the current space.
    pub embedded: usize,
    pub space: Option<String>,
}

/// A search hit with its source, account and best chunk.
#[derive(Debug, Clone)]
pub struct ScopedHit {
    pub hit: SearchHit,
    pub source: String,
    /// The document's `metadata.account`, if it has one.
    pub account: Option<String>,
    /// Heading path and full text of the best-matching chunk.
    pub heading: String,
    pub text: String,
    /// The document's structure (source, path, properties).
    pub meta: DocMeta,
}

#[derive(Clone)]
struct PendingEmbedding {
    chunk_id: i64,
    hash: String,
    text: String,
}

impl Kb {
    /// Loads sqlite-vec into the connection, applies `kb/*` migrations and
    /// prepares the vec0 table for the embedder's space. Without an embedder
    /// the knowledge base is keyword-only.
    pub fn open(db: Db, embedder: Option<Arc<dyn Embedder>>) -> Result<Self> {
        {
            let conn = db.conn().map_err(store_err)?;
            vec::load(&conn)?;
        }
        db.migrate(MIGRATIONS).map_err(store_err)?;
        let space = match embedder {
            Some(e) => {
                let conn = db.conn().map_err(store_err)?;
                let table = ensure_space(&conn, e.space(), e.dimensions())?;
                Some(Space { embedder: e, table })
            }
            None => None,
        };
        Ok(Self {
            db,
            space,
            chunking: ChunkConfig::default(),
        })
    }

    pub fn with_chunking(mut self, cfg: ChunkConfig) -> Self {
        self.chunking = cfg;
        self
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    async fn blocking<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = db.conn().map_err(store_err)?;
            f(&mut conn)
        })
        .await
        .map_err(store_err)?
    }

    /// Ids of all documents from `source`, e.g. to delete ones that vanished.
    pub async fn document_ids(&self, source: &str) -> Result<Vec<String>> {
        let source = source.to_string();
        self.blocking(move |conn| {
            let mut stmt = conn
                .prepare("SELECT id FROM kb_documents WHERE source = ?1 ORDER BY id")
                .map_err(store_err)?;
            let rows = stmt
                .query_map([source], |r| r.get(0))
                .map_err(store_err)?
                .collect::<rusqlite::Result<Vec<String>>>()
                .map_err(store_err)?;
            Ok(rows)
        })
        .await
    }

    pub async fn stats(&self) -> Result<Stats> {
        let space = self.space.clone();
        self.blocking(move |conn| {
            let count = |sql: &str| -> Result<usize> {
                conn.query_row(sql, [], |r| r.get::<_, i64>(0))
                    .map(|n| n as usize)
                    .map_err(store_err)
            };
            Ok(Stats {
                documents: count("SELECT COUNT(*) FROM kb_documents")?,
                chunks: count("SELECT COUNT(*) FROM kb_chunks")?,
                embedded: match &space {
                    Some(s) => count(&format!("SELECT COUNT(*) FROM {}", s.table))?,
                    None => 0,
                },
                space: space.map(|s| s.embedder.space().to_string()),
            })
        })
        .await
    }

    /// Embeds chunks that have no vector in the current space yet (after
    /// the embedder was down, or after switching models). Returns how many
    /// chunks were embedded.
    pub async fn backfill_embeddings(&self) -> Result<usize> {
        let Some(space) = self.space.clone() else {
            return Ok(0);
        };
        let table = space.table.clone();
        let pending = self
            .blocking(move |conn| {
                let mut stmt = conn
                    .prepare(&format!(
                        "SELECT c.id, c.content_hash, d.title, c.heading, c.text,
                             COALESCE(m.context, '')
                         FROM kb_chunks c JOIN kb_documents d ON d.id = c.document_id
                         LEFT JOIN kb_document_meta m ON m.document_id = d.id
                         WHERE c.id NOT IN (SELECT chunk_id FROM {table})
                         ORDER BY c.id"
                    ))
                    .map_err(store_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(PendingEmbedding {
                            chunk_id: r.get(0)?,
                            hash: r.get(1)?,
                            text: embed_text_with(
                                &r.get::<_, String>(2)?,
                                &r.get::<_, String>(3)?,
                                &r.get::<_, String>(5)?,
                                &r.get::<_, String>(4)?,
                            ),
                        })
                    })
                    .map_err(store_err)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(store_err)?;
                Ok(rows)
            })
            .await?;
        let mut done = 0;
        for batch in pending.chunks(64) {
            done += self.embed_pending(&space, batch.to_vec()).await?;
        }
        Ok(done)
    }

    /// Embeds chunks (cached vectors first) and stores their vectors.
    async fn embed_pending(&self, space: &Space, pending: Vec<PendingEmbedding>) -> Result<usize> {
        if pending.is_empty() {
            return Ok(0);
        }
        // Reuse cached vectors for identical text.
        let space_id = space.embedder.space().to_string();
        let table = space.table.clone();
        let (sid, tbl) = (space_id.clone(), table.clone());
        let pending = self
            .blocking(move |conn| {
                let tx = conn.transaction().map_err(store_err)?;
                let mut missing = Vec::new();
                for p in pending {
                    let cached: Option<Vec<u8>> = tx
                        .query_row(
                            "SELECT vector FROM kb_embeddings WHERE space = ?1 AND content_hash = ?2",
                            params![sid, p.hash],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(store_err)?;
                    match cached {
                        Some(bytes) => {
                            insert_vector(&tx, &tbl, p.chunk_id, &p.hash, &bytes)?;
                        }
                        None => missing.push(p),
                    }
                }
                tx.commit().map_err(store_err)?;
                Ok(missing)
            })
            .await?;
        if pending.is_empty() {
            return Ok(0);
        }

        // Embed each distinct text once.
        let mut unique: Vec<(String, String)> = Vec::new();
        for p in &pending {
            if !unique.iter().any(|(h, _)| *h == p.hash) {
                unique.push((p.hash.clone(), p.text.clone()));
            }
        }
        let texts: Vec<String> = unique.iter().map(|(_, t)| t.clone()).collect();
        let vectors = space.embedder.embed(&texts).await?;
        let by_hash: HashMap<String, Vec<u8>> = unique
            .into_iter()
            .zip(vectors)
            .map(|((h, _), v)| (h, vector_bytes(&v)))
            .collect();
        self.blocking(move |conn| {
            let tx = conn.transaction().map_err(store_err)?;
            for (hash, bytes) in &by_hash {
                // Cache only text some chunk still has; the rest is stale.
                tx.execute(
                    "INSERT OR REPLACE INTO kb_embeddings (space, content_hash, vector)
                     SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM kb_chunks WHERE content_hash = ?2)",
                    params![space_id, hash, bytes],
                )
                .map_err(store_err)?;
            }
            let mut stored = 0;
            for p in &pending {
                if insert_vector(&tx, &table, p.chunk_id, &p.hash, &by_hash[&p.hash])? {
                    stored += 1;
                }
            }
            tx.commit().map_err(store_err)?;
            Ok(stored)
        })
        .await
    }

    /// Hybrid search like [`KnowledgeBase::search`], returning each hit's
    /// source, account and best chunk too. With `accounts`, only documents
    /// whose `metadata.account` is in the list match (documents without an
    /// account never do), e.g. to honour a token's account scopes.
    pub async fn search_scoped(
        &self,
        query: &SearchQuery,
        accounts: Option<&[String]>,
    ) -> Result<Vec<ScopedHit>> {
        let filter = DocFilter {
            project: query.project.clone(),
            exclude_projects: query.exclude_projects.clone(),
            sources: query.sources.clone(),
            accounts: accounts.map(<[String]>::to_vec),
            ..DocFilter::default()
        };
        self.search_filtered(&query.text, query.limit, &filter)
            .await
    }

    /// Hybrid search over the documents `filter` admits: the best chunk of
    /// each, best first. Every filter applies inside both rankings, before
    /// their candidate cut, so documents left out never crowd out others.
    pub async fn search_filtered(
        &self,
        text: &str,
        limit: usize,
        filter: &DocFilter,
    ) -> Result<Vec<ScopedHit>> {
        let limit = if limit == 0 { 10 } else { limit };
        let candidates = (limit * CANDIDATES_PER_HIT).max(20);

        let query_vec = match &self.space {
            Some(space) if !text.trim().is_empty() => {
                match space.embedder.embed_query(text).await {
                    Ok(v) => Some((space.table.clone(), vector_bytes(&v))),
                    Err(e) => {
                        tracing::warn!("kb: vector search skipped: {e}");
                        None
                    }
                }
            }
            _ => None,
        };
        let fts = Self::fts_query(text);
        let filter = filter.clone();

        self.blocking(move |conn| {
            // Filters shared by both rankings, applied on the joined document.
            let (cond, filter_params) = filter.sql();

            // chunk id -> (fused score, snippet)
            let mut scores: HashMap<i64, f32> = HashMap::new();
            let mut snippets: HashMap<i64, String> = HashMap::new();

            if let Some(fts) = &fts {
                let sql = format!(
                    "SELECT c.id, snippet(kb_fts, 2, '', '', '…', 32)
                     FROM kb_fts JOIN kb_chunks c ON c.id = kb_fts.rowid
                     JOIN kb_documents d ON d.id = c.document_id
                     WHERE kb_fts MATCH ?{cond}
                     ORDER BY bm25(kb_fts, 4.0, 2.0, 1.0) LIMIT {candidates}"
                );
                let mut stmt = conn.prepare(&sql).map_err(store_err)?;
                let params = std::iter::once(rusqlite::types::Value::from(fts.clone()))
                    .chain(filter_params.iter().cloned());
                let rows = stmt
                    .query_map(params_from_iter(params), |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(store_err)?;
                for (rank, row) in rows.enumerate() {
                    let (id, snippet) = row.map_err(store_err)?;
                    *scores.entry(id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
                    snippets.insert(id, snippet);
                }
            }

            if let Some((table, bytes)) = &query_vec {
                // Project and sources run as vec0 metadata columns; the rest
                // as one `chunk_id IN (...)` constraint inside the KNN.
                let rest = DocFilter {
                    project: None,
                    sources: Vec::new(),
                    ..filter.clone()
                };
                let (rest_cond, rest_params) = rest.sql();
                let only = VectorFilter {
                    project: filter.project.as_deref(),
                    sources: &filter.sources,
                    docs: (!rest_cond.is_empty())
                        .then_some((rest_cond.as_str(), rest_params.as_slice())),
                    ..VectorFilter::default()
                };
                let ids = vector_ranked(conn, table, bytes, only, candidates)?;
                let mut check = conn
                    .prepare(&format!(
                        "SELECT 1 FROM kb_chunks c JOIN kb_documents d ON d.id = c.document_id
                         WHERE c.id = ?{cond}"
                    ))
                    .map_err(store_err)?;
                let mut rank = 0;
                for id in ids {
                    let params = std::iter::once(rusqlite::types::Value::from(id))
                        .chain(filter_params.iter().cloned());
                    let ok = check.exists(params_from_iter(params)).map_err(store_err)?;
                    if ok {
                        *scores.entry(id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
                        rank += 1;
                    }
                }
            }

            // Best chunk per document.
            let mut ranked: Vec<(i64, f32)> = scores.into_iter().collect();
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let mut seen = std::collections::HashSet::new();
            let mut hits = Vec::new();
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {}, c.text, c.heading
                     FROM kb_chunks c
                     JOIN kb_documents d ON d.id = c.document_id WHERE c.id = ?1",
                    meta::DOC_COLUMNS
                ))
                .map_err(store_err)?;
            for (chunk_id, score) in ranked {
                if hits.len() >= limit {
                    break;
                }
                let (doc, text, heading) = stmt
                    .query_row([chunk_id], |r| {
                        Ok((
                            meta::doc_from_row(r)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, String>(8)?,
                        ))
                    })
                    .map_err(store_err)?;
                if !seen.insert(doc.id.clone()) {
                    continue;
                }
                let snippet = snippets
                    .remove(&chunk_id)
                    .unwrap_or_else(|| text.chars().take(240).collect());
                hits.push(ScopedHit {
                    hit: SearchHit {
                        document_id: doc.id,
                        title: doc.title,
                        snippet,
                        url: doc.url,
                        project: doc.project,
                        score,
                    },
                    source: doc.source,
                    account: doc.meta.account.clone(),
                    heading,
                    text,
                    meta: doc.meta,
                });
            }
            Ok(hits)
        })
        .await
    }

    /// One document with its body, or `None`.
    pub async fn get_document(&self, id: &str) -> Result<Option<StoredDocument>> {
        let id = id.to_owned();
        self.blocking(move |conn| meta::get(conn, &id)).await
    }

    /// Ids of the documents made from Notion page `page_id` (any form of
    /// the id), in any account.
    pub async fn documents_for_page(&self, page_id: &str) -> Result<Vec<String>> {
        let page_id = page_id.to_owned();
        self.blocking(move |conn| {
            let mut stmt = conn
                .prepare("SELECT document_id FROM kb_document_meta WHERE page_id = ?1 ORDER BY document_id")
                .map_err(store_err)?;
            let rows = stmt
                .query_map([page_id], |r| r.get(0))
                .map_err(store_err)?
                .collect::<rusqlite::Result<Vec<String>>>()
                .map_err(store_err)?;
            Ok(rows)
        })
        .await
    }

    /// Documents `filter` admits, ordered by source name, then path (a
    /// parent before its children), without their bodies.
    pub async fn list_documents(
        &self,
        filter: &DocFilter,
        offset: usize,
        limit: usize,
    ) -> Result<Listing> {
        let filter = filter.clone();
        self.blocking(move |conn| meta::list(conn, &filter, offset, limit))
            .await
    }

    /// Document count per knowledge source (`source_id`).
    pub async fn counts_by_source(&self) -> Result<HashMap<String, usize>> {
        self.blocking(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, COUNT(*) FROM kb_document_meta
                     WHERE source_id IS NOT NULL GROUP BY source_id",
                )
                .map_err(store_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
                })
                .map_err(store_err)?
                .collect::<rusqlite::Result<HashMap<_, _>>>()
                .map_err(store_err)?;
            Ok(rows)
        })
        .await
    }

    fn fts_query(text: &str) -> Option<String> {
        let terms: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.chars().count() >= 2)
            .map(|t| format!("\"{}\"", t.to_lowercase()))
            .collect();
        (!terms.is_empty()).then(|| terms.join(" OR "))
    }
}

/// Registers the space and creates its vec0 table if needed.
fn ensure_space(conn: &Connection, space: &str, dims: usize) -> Result<String> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT dimensions, vec_table FROM kb_spaces WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(store_err)?;
    if let Some((d, table)) = existing {
        if d as usize != dims {
            return Err(Error::Config(format!(
                "embedding space {space} was created with {d} dimensions, embedder has {dims}"
            )));
        }
        return Ok(table);
    }
    let n: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(rowid), 0) + 1 FROM kb_spaces",
            [],
            |r| r.get(0),
        )
        .map_err(store_err)?;
    let table = format!("kb_vec_{n}");
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS {table} USING vec0(
             chunk_id INTEGER PRIMARY KEY,
             embedding float[{dims}] distance_metric=cosine,
             project TEXT,
             source TEXT
         );"
    ))
    .map_err(store_err)?;
    conn.execute(
        "INSERT INTO kb_spaces (space, dimensions, vec_table) VALUES (?1, ?2, ?3)",
        params![space, dims as i64, table],
    )
    .map_err(store_err)?;
    Ok(table)
}

/// Stores the vector for `chunk_id` if that chunk still holds the text the
/// vector was computed from. Chunk ids are reused after a replacement, so a
/// slow embedding of old text must not land on a new chunk; it is dropped.
fn insert_vector(
    conn: &Connection,
    table: &str,
    chunk_id: i64,
    content_hash: &str,
    bytes: &[u8],
) -> Result<bool> {
    let meta: Option<(String, String)> = conn
        .query_row(
            "SELECT COALESCE(d.project, ''), d.source FROM kb_chunks c
             JOIN kb_documents d ON d.id = c.document_id
             WHERE c.id = ?1 AND c.content_hash = ?2",
            params![chunk_id, content_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(store_err)?;
    let Some((project, source)) = meta else {
        tracing::debug!(chunk_id, "kb: discarding stale embedding");
        return Ok(false);
    };
    conn.execute(
        &format!("DELETE FROM {table} WHERE chunk_id = ?1"),
        [chunk_id],
    )
    .map_err(store_err)?;
    conn.execute(
        &format!(
            "INSERT INTO {table} (chunk_id, embedding, project, source) VALUES (?1, ?2, ?3, ?4)"
        ),
        params![chunk_id, bytes, project, source],
    )
    .map_err(store_err)?;
    Ok(true)
}

/// Which chunks [`vector_ranked`] may return.
#[derive(Debug, Clone, Copy, Default)]
struct VectorFilter<'a> {
    project: Option<&'a str>,
    /// Leave out these projects' documents.
    excluded: &'a [String],
    sources: &'a [String],
    accounts: Option<&'a [String]>,
    /// Further conditions over `kb_documents d` ([`DocFilter::sql`]).
    docs: Option<(&'a str, &'a [rusqlite::types::Value])>,
}

/// Nearest chunks to the query vector, best first, at most `candidates`.
///
/// Filters run inside the KNN, so they apply before the top-k cut and
/// excluded chunks can never crowd out allowed ones: project and source
/// through vec0 metadata columns (with several sources there is one KNN per
/// source and the results are merged by distance), accounts and excluded
/// projects through `chunk_id IN (...)` constraints, which vec0 applies
/// while it scans. With `accounts`, only chunks of documents whose
/// `metadata.account` is listed match, as in [`Kb::search_scoped`].
fn vector_ranked(
    conn: &Connection,
    table: &str,
    query: &[u8],
    filter: VectorFilter<'_>,
    candidates: usize,
) -> Result<Vec<i64>> {
    let VectorFilter {
        project,
        excluded,
        sources,
        accounts,
        docs,
    } = filter;
    if accounts.is_some_and(<[String]>::is_empty) {
        return Ok(Vec::new());
    }
    let mut unique: Vec<&str> = sources.iter().map(String::as_str).collect();
    unique.sort_unstable();
    unique.dedup();
    let per_source: Vec<Option<&str>> = if unique.is_empty() {
        vec![None]
    } else {
        unique.into_iter().map(Some).collect()
    };
    let mut found: Vec<(f64, i64)> = Vec::new();
    for source in per_source {
        let mut sql = format!(
            "SELECT v.distance, v.chunk_id FROM {table} v
             WHERE v.embedding MATCH ? AND k = {candidates}"
        );
        let mut params: Vec<rusqlite::types::Value> = vec![query.to_vec().into()];
        if let Some(p) = project {
            sql.push_str(" AND v.project = ?");
            params.push(p.to_string().into());
        }
        if let Some(s) = source {
            sql.push_str(" AND v.source = ?");
            params.push(s.to_string().into());
        }
        // Before the `k` limit, so excluded chunks take no candidate slots.
        if !excluded.is_empty() {
            sql.push_str(&format!(
                " AND v.chunk_id IN (SELECT c.id FROM kb_chunks c
                     JOIN kb_documents d ON d.id = c.document_id
                     WHERE d.project IS NULL OR d.project NOT IN ({}))",
                vec!["?"; excluded.len()].join(", ")
            ));
            params.extend(excluded.iter().map(|p| p.clone().into()));
        }
        if let Some(accounts) = accounts {
            sql.push_str(&format!(
                " AND v.chunk_id IN (SELECT c.id FROM kb_chunks c
                     JOIN kb_documents d ON d.id = c.document_id
                     WHERE json_extract(d.metadata, '$.account') IN ({}))",
                vec!["?"; accounts.len()].join(", ")
            ));
            params.extend(accounts.iter().map(|a| a.clone().into()));
        }
        if let Some((cond, values)) = docs {
            sql.push_str(&format!(
                " AND v.chunk_id IN (SELECT c.id FROM kb_chunks c
                     JOIN kb_documents d ON d.id = c.document_id WHERE 1{cond})"
            ));
            params.extend(values.iter().cloned());
        }
        let mut stmt = conn.prepare(&sql).map_err(store_err)?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(store_err)?
            .collect::<rusqlite::Result<Vec<(f64, i64)>>>()
            .map_err(store_err)?;
        found.extend(rows.into_iter().filter(|(d, _)| *d <= MAX_VECTOR_DISTANCE));
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    found.truncate(candidates);
    Ok(found.into_iter().map(|(_, id)| id).collect())
}

/// Removes a document's chunks from FTS, every vec0 table and the chunk table.
fn delete_chunks(conn: &Connection, document_id: &str) -> Result<()> {
    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT vec_table FROM kb_spaces")
            .map_err(store_err)?;
        stmt.query_map([], |r| r.get(0))
            .map_err(store_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(store_err)?
    };
    let sub = "SELECT id FROM kb_chunks WHERE document_id = ?1";
    conn.execute(
        &format!("DELETE FROM kb_fts WHERE rowid IN ({sub})"),
        [document_id],
    )
    .map_err(store_err)?;
    for t in tables {
        conn.execute(
            &format!("DELETE FROM {t} WHERE chunk_id IN ({sub})"),
            [document_id],
        )
        .map_err(store_err)?;
    }
    conn.execute(
        "DELETE FROM kb_chunks WHERE document_id = ?1",
        [document_id],
    )
    .map_err(store_err)?;
    Ok(())
}

/// Drops cached vectors no chunk uses any more.
fn gc_embeddings(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM kb_embeddings WHERE content_hash NOT IN (SELECT content_hash FROM kb_chunks)",
        [],
    )
    .map_err(store_err)?;
    Ok(())
}

fn doc_hash(doc: &Document, context: &str) -> String {
    let mut s = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        doc.source,
        doc.title,
        doc.project.as_deref().unwrap_or(""),
        doc.body
    );
    if !context.is_empty() {
        s.push('\u{1f}');
        s.push_str(context);
    }
    hex_sha256(&s)
}

#[async_trait]
impl KnowledgeBase for Kb {
    async fn upsert(&self, doc: Document) -> Result<()> {
        let mut chunks = chunk_markdown(&doc.body, &self.chunking);
        if chunks.is_empty() {
            chunks.push(Chunk {
                heading: String::new(),
                text: doc.title.clone(),
            });
        }
        let meta = DocMeta::from_metadata(&doc.metadata);
        let context = meta.context(&doc.title);
        let hash = doc_hash(&doc, &context);
        let space = self.space.clone();
        let table = space.as_ref().map(|s| s.table.clone());
        let space_id = space.as_ref().map(|s| s.embedder.space().to_string());

        let pending = self
            .blocking(move |conn| {
                let tx = conn.transaction().map_err(store_err)?;
                let unchanged: bool = tx
                    .query_row(
                        "SELECT body_hash = ?2 FROM kb_documents WHERE id = ?1",
                        params![doc.id, hash],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(store_err)?
                    .unwrap_or(false);
                let metadata = serde_json::to_string(&doc.metadata).map_err(store_err)?;
                tx.execute(
                    "INSERT INTO kb_documents (id, source, title, url, project, updated_at, metadata, body_hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET source = ?2, title = ?3, url = ?4, project = ?5,
                         updated_at = ?6, metadata = ?7, body_hash = ?8, indexed_at = datetime('now')",
                    params![
                        doc.id,
                        doc.source,
                        doc.title,
                        doc.url,
                        doc.project,
                        doc.updated_at.to_rfc3339(),
                        metadata,
                        hash
                    ],
                )
                .map_err(store_err)?;
                meta::store(&tx, &doc, &meta, &context)?;
                if unchanged {
                    tx.commit().map_err(store_err)?;
                    return Ok(Vec::new());
                }

                delete_chunks(&tx, &doc.id)?;
                let mut pending = Vec::new();
                for (ord, c) in chunks.iter().enumerate() {
                    let text = embed_text_with(&doc.title, &c.heading, &context, &c.text);
                    let content_hash = hex_sha256(&text);
                    tx.execute(
                        "INSERT INTO kb_chunks (document_id, ord, heading, text, content_hash)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![doc.id, ord as i64, c.heading, c.text, content_hash],
                    )
                    .map_err(store_err)?;
                    let chunk_id = tx.last_insert_rowid();
                    tx.execute(
                        "INSERT INTO kb_fts (rowid, title, heading, text) VALUES (?1, ?2, ?3, ?4)",
                        params![chunk_id, doc.title, fts_heading(&c.heading, &context), c.text],
                    )
                    .map_err(store_err)?;
                    if let (Some(table), Some(space_id)) = (&table, &space_id) {
                        let cached: Option<Vec<u8>> = tx
                            .query_row(
                                "SELECT vector FROM kb_embeddings WHERE space = ?1 AND content_hash = ?2",
                                params![space_id, content_hash],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(store_err)?;
                        match cached {
                            Some(bytes) => {
                                insert_vector(&tx, table, chunk_id, &content_hash, &bytes)?;
                            }
                            None => pending.push(PendingEmbedding {
                                chunk_id,
                                hash: content_hash,
                                text,
                            }),
                        }
                    }
                }
                gc_embeddings(&tx)?;
                tx.commit().map_err(store_err)?;
                Ok(pending)
            })
            .await?;

        if let Some(space) = &space
            && let Err(e) = self.embed_pending(space, pending).await
        {
            // Keyword search still works; backfill_embeddings() catches up.
            tracing::warn!("kb: embedding deferred: {e}");
        }
        Ok(())
    }

    async fn delete(&self, document_id: &str) -> Result<()> {
        let id = document_id.to_string();
        self.blocking(move |conn| {
            let tx = conn.transaction().map_err(store_err)?;
            delete_chunks(&tx, &id)?;
            tx.execute("DELETE FROM kb_documents WHERE id = ?1", [&id])
                .map_err(store_err)?;
            meta::remove(&tx, &id)?;
            gc_embeddings(&tx)?;
            tx.commit().map_err(store_err)?;
            Ok(())
        })
        .await
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        let hits = self.search_scoped(query, None).await?;
        Ok(hits.into_iter().map(|h| h.hit).collect())
    }
}

#[cfg(test)]
mod tests;
