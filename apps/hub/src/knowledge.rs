//! The knowledge base on the hub: Notion project pages are rendered to
//! Markdown and indexed in `atrium_kb` (FTS5 + sqlite-vec, in the hub's
//! own database), so agents can search them.
//!
//! - Every project in the registry with a Notion page is ingested, from
//!   every account (reading is allowed in read-only accounts too). A page is
//!   re-rendered only when its `last_edited_time` (or its project, or the
//!   renderer) changed; that state is kept in `knowledge_pages`.
//! - Documents whose project left the registry are deleted, unless their
//!   account's discovery failed in the last registry refresh.
//! - Pages are upserted keyword-only, then embedded in one backfill. The
//!   embedders (Mac, PC) are often unreachable; that is logged and retried,
//!   and keyword search keeps working meanwhile.
//! - Each document carries its account in `metadata.account`, so a search
//!   can be limited to the accounts a token may read.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use atrium_core::config::Config;
use atrium_core::context::{Document, KnowledgeBase, SearchQuery};
use atrium_core::model::Project;
use atrium_kb::Kb;
use atrium_notion::content::{self, RENDER_VERSION, RenderLimits, Rendered};
use atrium_notion::schema::normalize_id;
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::Subcommand;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::db;
use crate::registry::Registry;

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "knowledge/0001_pages",
    sql: "CREATE TABLE knowledge_pages (
              document_id TEXT PRIMARY KEY,
              account TEXT NOT NULL,
              page_id TEXT NOT NULL,
              project TEXT NOT NULL,
              last_edited TEXT NOT NULL,
              render_version INTEGER NOT NULL,
              ingested_at TEXT NOT NULL DEFAULT (datetime('now'))
          );",
}];

/// Source name of the documents made from Notion project pages.
pub const PROJECT_PAGES: &str = "notion-project-pages";

/// How often project pages are checked for edits.
const INGEST_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often embedding is retried while some chunks have no vector.
const BACKFILL_EVERY: Duration = Duration::from_secs(15 * 60);
/// Pause after the first registry refresh before the first ingest.
const FIRST_INGEST_DELAY: Duration = Duration::from_secs(30);
/// How often the loop looks for the first registry refresh.
const REFRESH_POLL: Duration = Duration::from_secs(10);
/// Most hits one search returns.
const MAX_LIMIT: usize = 50;

/// What ingestion needs to know about a page.
#[derive(Debug, Clone)]
pub struct PageInfo {
    pub title: String,
    pub url: Option<String>,
    pub last_edited: DateTime<Utc>,
    pub trashed: bool,
}

/// Where project pages are read from: Notion, or a fake in tests.
#[async_trait]
pub trait PageSource: Send + Sync {
    /// The account is configured (its documents may only be deleted when
    /// it is gone or the registry has projects for it).
    fn has_account(&self, account: &str) -> bool;
    async fn page(&self, account: &str, page_id: &str) -> anyhow::Result<PageInfo>;
    async fn render(
        &self,
        account: &str,
        page_id: &str,
        limits: RenderLimits,
    ) -> anyhow::Result<Rendered>;
}

#[async_trait]
impl PageSource for crate::notion::Hub {
    fn has_account(&self, account: &str) -> bool {
        self.connector().client(account).is_ok()
    }

    async fn page(&self, account: &str, page_id: &str) -> anyhow::Result<PageInfo> {
        let page = self
            .connector()
            .client(account)?
            .retrieve_page(page_id)
            .await?;
        Ok(PageInfo {
            title: page.title(),
            url: page.url.clone(),
            last_edited: page.last_edited_time,
            trashed: page.is_trashed(),
        })
    }

    async fn render(
        &self,
        account: &str,
        page_id: &str,
        limits: RenderLimits,
    ) -> anyhow::Result<Rendered> {
        let client = self.connector().client(account)?;
        Ok(content::render_page(client, page_id, limits).await?)
    }
}

/// Narrows a search. Empty fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub project: Option<String>,
    /// Leave out documents of these projects (archived ones).
    pub exclude_projects: Vec<String>,
    /// Only documents from these accounts (a token's account scopes).
    /// `Some(vec![])` matches nothing; documents without an account match
    /// only when this is `None`.
    pub accounts: Option<Vec<String>>,
    /// Only these sources, e.g. [`PROJECT_PAGES`].
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub document_id: String,
    pub title: String,
    pub url: Option<String>,
    pub project: Option<String>,
    pub source: String,
    pub account: Option<String>,
    /// Heading path of the best-matching chunk, e.g. `Plan > Risks`.
    pub heading: String,
    /// A short excerpt around the match.
    pub snippet: String,
    /// The whole best-matching chunk.
    pub text: String,
    /// Fused rank score; higher is better, only comparable within a search.
    pub score: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IngestReport {
    /// Project pages in the registry.
    pub pages: usize,
    pub upserted: usize,
    pub unchanged: usize,
    pub deleted: usize,
    /// Pages that could not be read; their last version is kept.
    pub failed: usize,
    /// Pages cut short by the render limits.
    pub truncated: usize,
}

/// A project page to ingest.
struct Wanted<'a> {
    project: &'a Project,
    account: String,
    page_id: String,
}

pub struct Knowledge {
    /// With the embedder: search and backfill.
    kb: Kb,
    /// Keyword-only: ingestion, so a sleeping embedder never slows it down.
    ingest_kb: Kb,
    db: Db,
    embedder: bool,
    limits: RenderLimits,
}

impl Knowledge {
    /// Opens the knowledge base on the hub's database. The embedder comes
    /// from the `kb` config section; without one, or when it cannot be
    /// built, the knowledge base is keyword-only.
    pub fn open(db: Db, config: &Config) -> anyhow::Result<Self> {
        let embedder = match &config.kb {
            Some(kb) => match atrium_ai::embed::from_config(Some(kb), config.ai.as_ref()) {
                Ok(e) => Some(e),
                Err(e) => {
                    tracing::warn!(error = %e, "kb: cannot build the embedder; keyword search only");
                    None
                }
            },
            None => None,
        };
        let kb = match embedder {
            Some(e) => match Kb::open(db.clone(), Some(e)) {
                Ok(kb) => Some(kb),
                Err(e) => {
                    tracing::warn!(error = %e, "kb: embedding space unusable; keyword search only");
                    None
                }
            },
            None => None,
        };
        let ingest_kb = Kb::open(db.clone(), None).context("opening the knowledge base")?;
        db.migrate(MIGRATIONS)?;
        Ok(Self {
            embedder: kb.is_some(),
            kb: kb.unwrap_or_else(|| ingest_kb.clone()),
            ingest_kb,
            db,
            limits: RenderLimits::default(),
        })
    }

    #[cfg(test)]
    fn with_embedder(db: Db, embedder: Option<Arc<dyn atrium_ai::Embedder>>) -> Self {
        let ingest_kb = Kb::open(db.clone(), None).unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Self {
            embedder: embedder.is_some(),
            kb: match embedder {
                Some(e) => Kb::open(db.clone(), Some(e)).unwrap(),
                None => ingest_kb.clone(),
            },
            ingest_kb,
            db,
            limits: RenderLimits::default(),
        }
    }

    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        filter: SearchFilter,
    ) -> anyhow::Result<Vec<Hit>> {
        let q = SearchQuery {
            text: query.to_owned(),
            limit: limit.clamp(1, MAX_LIMIT),
            project: filter.project,
            sources: filter.sources,
            exclude_projects: filter.exclude_projects,
        };
        let hits = self
            .kb
            .search_scoped(&q, filter.accounts.as_deref())
            .await?;
        Ok(hits
            .into_iter()
            .map(|h| Hit {
                document_id: h.hit.document_id,
                title: h.hit.title,
                url: h.hit.url,
                project: h.hit.project,
                source: h.source,
                account: h.account,
                heading: h.heading,
                snippet: h.hit.snippet,
                text: h.text,
                score: h.hit.score,
            })
            .collect())
    }

    pub async fn stats(&self) -> anyhow::Result<atrium_kb::Stats> {
        Ok(self.kb.stats().await?)
    }

    /// Embeds chunks that have no vector yet. An unreachable embedder is
    /// expected (the Mac sleeps) and only logged. Returns whether chunks
    /// are still waiting for a vector.
    pub async fn backfill(&self) -> bool {
        if !self.embedder {
            return false;
        }
        match self.kb.backfill_embeddings().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(chunks = n, "kb: embedded"),
            Err(e) => tracing::info!(error = %e, "kb: embedding deferred"),
        }
        match self.kb.stats().await {
            Ok(s) => s.embedded < s.chunks,
            Err(e) => {
                tracing::warn!(error = %e, "kb: cannot read stats");
                true
            }
        }
    }

    /// Brings the documents of the registry's project pages up to date: one
    /// page at a time, skipping pages not edited since the last ingest, and
    /// deleting documents whose project is gone. `discovered` are the
    /// accounts whose discovery succeeded in the refresh that produced
    /// `projects` ([`Registry::discovered`]).
    pub async fn ingest(
        &self,
        projects: &[Project],
        discovered: &[String],
        source: &dyn PageSource,
    ) -> anyhow::Result<IngestReport> {
        let mut report = IngestReport::default();
        let mut wanted: BTreeMap<String, Wanted<'_>> = BTreeMap::new();
        let mut accounts: BTreeSet<&str> = BTreeSet::new();
        for p in projects {
            let Some(page) = &p.page else { continue };
            if page.container.connector != "notion" {
                continue;
            }
            accounts.insert(&page.container.account);
            let page_id = normalize_id(&page.external_id);
            let id = document_id(&page.container.account, &page_id);
            wanted.entry(id).or_insert(Wanted {
                project: p,
                account: page.container.account.clone(),
                page_id,
            });
        }
        report.pages = wanted.len();

        for (id, w) in &wanted {
            match self.ingest_page(id, w, source).await {
                Ok(Outcome::Upserted { truncated }) => {
                    report.upserted += 1;
                    report.truncated += usize::from(truncated);
                }
                Ok(Outcome::Unchanged) => report.unchanged += 1,
                Ok(Outcome::Trashed) => report.deleted += 1,
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(
                        account = %w.account,
                        project = %w.project.id,
                        error = %e,
                        "kb: cannot ingest project page; keeping the last version"
                    );
                }
            }
        }

        // A project that left the registry takes its document with it, when
        // its account's inventory is known: discovery succeeded (even with no
        // projects at all), or the account has projects (snapshots that do
        // not record discovery). An account whose discovery failed keeps its
        // documents until it answers again, or is removed from the config.
        for id in self.ingest_kb.document_ids(PROJECT_PAGES).await? {
            if wanted.contains_key(&id) {
                continue;
            }
            let account = self.state_account(&id).await?.or_else(|| account_of(&id));
            let gone = account.as_deref().is_none_or(|a| {
                discovered.iter().any(|d| d == a) || accounts.contains(a) || !source.has_account(a)
            });
            if gone {
                self.remove(&id).await?;
                report.deleted += 1;
            }
        }
        Ok(report)
    }

    async fn ingest_page(
        &self,
        id: &str,
        w: &Wanted<'_>,
        source: &dyn PageSource,
    ) -> anyhow::Result<Outcome> {
        let info = source.page(&w.account, &w.page_id).await?;
        if info.trashed {
            self.remove(id).await?;
            return Ok(Outcome::Trashed);
        }
        let edited = info
            .last_edited
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        if self.is_current(id, &edited, &w.project.id).await? {
            return Ok(Outcome::Unchanged);
        }
        let rendered = source.render(&w.account, &w.page_id, self.limits).await?;
        if rendered.truncated {
            tracing::info!(
                project = %w.project.id,
                blocks = rendered.blocks,
                "kb: project page cut short by the render limits"
            );
        }
        let mut metadata = Map::new();
        metadata.insert("account".into(), Value::from(w.account.clone()));
        metadata.insert("page_id".into(), Value::from(w.page_id.clone()));
        metadata.insert("project_name".into(), Value::from(w.project.name.clone()));
        let title = if info.title.trim().is_empty() {
            w.project.name.clone()
        } else {
            info.title.trim().to_owned()
        };
        self.ingest_kb
            .upsert(Document {
                id: id.to_owned(),
                source: PROJECT_PAGES.to_owned(),
                title,
                body: rendered.markdown,
                url: info.url,
                project: Some(w.project.id.clone()),
                updated_at: info.last_edited,
                metadata,
            })
            .await?;
        let (db, id) = (self.db.clone(), id.to_owned());
        let (account, page_id, project) =
            (w.account.clone(), w.page_id.clone(), w.project.id.clone());
        db::blocking(move || -> anyhow::Result<()> {
            db.conn()?.execute(
                "INSERT INTO knowledge_pages (document_id, account, page_id, project, last_edited, render_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(document_id) DO UPDATE SET account = ?2, page_id = ?3, project = ?4,
                     last_edited = ?5, render_version = ?6, ingested_at = datetime('now')",
                params![id, account, page_id, project, edited, RENDER_VERSION],
            )?;
            Ok(())
        })
        .await?;
        Ok(Outcome::Upserted {
            truncated: rendered.truncated,
        })
    }

    /// The document exists and was made from this edit of the page, for
    /// this project, by this renderer.
    async fn is_current(&self, id: &str, edited: &str, project: &str) -> anyhow::Result<bool> {
        let (db, id, edited, project) = (
            self.db.clone(),
            id.to_owned(),
            edited.to_owned(),
            project.to_owned(),
        );
        db::blocking(move || {
            let current = db
                .conn()?
                .query_row(
                    "SELECT 1 FROM knowledge_pages s JOIN kb_documents d ON d.id = s.document_id
                     WHERE s.document_id = ?1 AND s.last_edited = ?2 AND s.project = ?3
                       AND s.render_version = ?4",
                    params![id, edited, project, RENDER_VERSION],
                    |_| Ok(()),
                )
                .optional()?;
            Ok(current.is_some())
        })
        .await
    }

    async fn state_account(&self, id: &str) -> anyhow::Result<Option<String>> {
        let (db, id) = (self.db.clone(), id.to_owned());
        db::blocking(move || {
            Ok(db
                .conn()?
                .query_row(
                    "SELECT account FROM knowledge_pages WHERE document_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await
    }

    async fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.ingest_kb.delete(id).await?;
        let (db, id) = (self.db.clone(), id.to_owned());
        db::blocking(move || {
            db.conn()?
                .execute("DELETE FROM knowledge_pages WHERE document_id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    /// One ingest pass over the current registry, then an embedding backfill.
    async fn pass(&self, pages: &dyn PageSource, registry: &RwLock<Registry>) {
        let (projects, discovered) = {
            let reg = read(registry);
            (reg.projects.clone(), reg.discovered.clone())
        };
        match self.ingest(&projects, &discovered, pages).await {
            Ok(r) => tracing::info!(
                pages = r.pages,
                upserted = r.upserted,
                unchanged = r.unchanged,
                deleted = r.deleted,
                failed = r.failed,
                "kb: project pages ingested"
            ),
            Err(e) => tracing::warn!(error = %e, "kb: project page ingest failed"),
        }
    }

    /// The background job: waits for the first registry refresh of this run
    /// (the saved snapshot may be stale), ingests shortly after and then
    /// every [`INGEST_EVERY`], and retries embedding every
    /// [`BACKFILL_EVERY`] while chunks have no vector.
    pub fn spawn(
        self: Arc<Self>,
        pages: Arc<dyn PageSource>,
        registry: Arc<RwLock<Registry>>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let saved = read(&registry).refreshed_at;
            while read(&registry).refreshed_at == saved {
                tokio::time::sleep(REFRESH_POLL).await;
            }
            tokio::time::sleep(FIRST_INGEST_DELAY).await;
            loop {
                self.pass(pages.as_ref(), &registry).await;
                let next_ingest = tokio::time::Instant::now() + INGEST_EVERY;
                while self.backfill().await {
                    let now = tokio::time::Instant::now();
                    if now + BACKFILL_EVERY >= next_ingest {
                        break;
                    }
                    tokio::time::sleep(BACKFILL_EVERY).await;
                }
                tokio::time::sleep_until(next_ingest).await;
            }
        })
    }

    /// `atrium-hub kb ...`.
    pub async fn run(
        &self,
        cmd: KbCommand,
        config: &Config,
        config_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        match cmd {
            KbCommand::Ingest { refresh } => {
                let hub = crate::notion::Hub::open(config.clone(), config_path, self.db.clone())?;
                let saved = if refresh {
                    None
                } else {
                    Registry::load(&self.db)?
                };
                let registry = match saved {
                    Some(r) => r,
                    None => {
                        crate::refresh_registry(
                            &hub,
                            &crate::accounts(config),
                            &self.db,
                            &RwLock::default(),
                        )
                        .await?
                    }
                };
                let r = self
                    .ingest(&registry.projects, &registry.discovered, &hub)
                    .await?;
                println!(
                    "{} project pages: {} upserted, {} unchanged, {} deleted, {} failed, {} truncated",
                    r.pages, r.upserted, r.unchanged, r.deleted, r.failed, r.truncated
                );
                let waiting = self.backfill().await;
                print_stats(&self.stats().await?);
                if waiting {
                    println!("some chunks have no vector yet (embedder unreachable?)");
                }
            }
            KbCommand::Search {
                query,
                limit,
                project,
                account,
            } => {
                let filter = SearchFilter {
                    project,
                    accounts: (!account.is_empty()).then_some(account),
                    ..SearchFilter::default()
                };
                let hits = self.search(&query, limit, filter).await?;
                for (i, h) in hits.iter().enumerate() {
                    println!(
                        "{:>2}. {:.4}  {}  [{}{}]",
                        i + 1,
                        h.score,
                        h.title,
                        h.project.as_deref().unwrap_or("-"),
                        h.account
                            .as_deref()
                            .map(|a| format!(" · {a}"))
                            .unwrap_or_default()
                    );
                    if let Some(url) = &h.url {
                        println!("    {url}");
                    }
                    println!("    {}", h.snippet.replace('\n', " "));
                }
                println!("{} hits", hits.len());
            }
            KbCommand::Stats => print_stats(&self.stats().await?),
        }
        Ok(())
    }
}

fn print_stats(s: &atrium_kb::Stats) {
    println!(
        "{} documents, {} chunks, {} embedded ({})",
        s.documents,
        s.chunks,
        s.embedded,
        s.space.as_deref().unwrap_or("keyword only")
    );
}

#[derive(Subcommand)]
pub enum KbCommand {
    /// Ingest the Notion project pages once and print a report.
    Ingest {
        /// Read the registry from Notion first instead of using the saved one.
        #[arg(long)]
        refresh: bool,
    },
    /// Search the knowledge base.
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        project: Option<String>,
        /// Only these accounts (repeatable).
        #[arg(long)]
        account: Vec<String>,
    },
    /// Documents, chunks and embedded chunks.
    Stats,
}

enum Outcome {
    Upserted { truncated: bool },
    Unchanged,
    Trashed,
}

fn document_id(account: &str, page_id: &str) -> String {
    format!("notion:{account}:{page_id}")
}

/// The account in a `notion:<account>:<page_id>` id.
fn account_of(id: &str) -> Option<String> {
    let rest = id.strip_prefix("notion:")?;
    rest.rsplit_once(':').map(|(a, _)| a.to_owned())
}

fn read(registry: &RwLock<Registry>) -> std::sync::RwLockReadGuard<'_, Registry> {
    registry.read().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    use atrium_ai::embed::MockEmbedder;
    use atrium_core::model::{ContainerRef, SourceRef};

    use super::*;

    const PAGE_A: &str = "a0000000-0000-4000-8000-00000000000a";
    const PAGE_B: &str = "a0000000-0000-4000-8000-00000000000b";
    const PAGE_W: &str = "a0000000-0000-4000-8000-0000000000ff";

    /// Invented project pages by (account, page id).
    #[derive(Default)]
    struct FakePages {
        accounts: Vec<String>,
        pages: Mutex<HashMap<(String, String), (PageInfo, String)>>,
        failing: Mutex<HashSet<String>>,
        renders: Mutex<Vec<String>>,
    }

    impl FakePages {
        fn new(accounts: &[&str]) -> Self {
            Self {
                accounts: accounts.iter().map(|a| a.to_string()).collect(),
                ..Self::default()
            }
        }

        fn set(&self, account: &str, page: &str, edited: &str, title: &str, body: &str) {
            self.pages.lock().unwrap().insert(
                (account.into(), page.into()),
                (
                    PageInfo {
                        title: title.into(),
                        url: Some(format!("https://www.notion.so/{}", page.replace('-', ""))),
                        last_edited: edited.parse().unwrap(),
                        trashed: false,
                    },
                    body.into(),
                ),
            );
        }

        fn trash(&self, account: &str, page: &str) {
            let mut pages = self.pages.lock().unwrap();
            pages
                .get_mut(&(account.into(), page.into()))
                .unwrap()
                .0
                .trashed = true;
        }

        fn renders(&self) -> usize {
            self.renders.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl PageSource for FakePages {
        fn has_account(&self, account: &str) -> bool {
            self.accounts.iter().any(|a| a == account)
        }

        async fn page(&self, account: &str, page_id: &str) -> anyhow::Result<PageInfo> {
            if self.failing.lock().unwrap().contains(page_id) {
                anyhow::bail!("notion 502");
            }
            let pages = self.pages.lock().unwrap();
            let (info, _) = pages
                .get(&(account.into(), page_id.into()))
                .ok_or_else(|| anyhow::anyhow!("not found"))?;
            Ok(info.clone())
        }

        async fn render(
            &self,
            account: &str,
            page_id: &str,
            _limits: RenderLimits,
        ) -> anyhow::Result<Rendered> {
            self.renders.lock().unwrap().push(page_id.into());
            let pages = self.pages.lock().unwrap();
            let (_, body) = &pages[&(account.to_owned(), page_id.to_owned())];
            Ok(Rendered {
                markdown: body.clone(),
                blocks: 1,
                truncated: false,
            })
        }
    }

    fn project(id: &str, account: &str, page: &str) -> Project {
        Project {
            id: id.into(),
            name: id.to_uppercase(),
            aliases: vec![],
            keywords: vec![],
            page: Some(SourceRef {
                container: ContainerRef {
                    connector: "notion".into(),
                    account: account.into(),
                    container_id: "workspace".into(),
                },
                external_id: page.into(),
            }),
            task_containers: vec![],
            calendar_containers: vec![],
            people: vec![],
        }
    }

    fn knowledge() -> Knowledge {
        let db = Db::open_in_memory().unwrap();
        crate::migrate(&db).unwrap();
        let config =
            Config::from_yaml("hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }").unwrap();
        Knowledge::open(db, &config).unwrap()
    }

    async fn titles(k: &Knowledge, q: &str, filter: SearchFilter) -> Vec<String> {
        let mut t: Vec<String> = k
            .search(q, 10, filter)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.title)
            .collect();
        t.sort();
        t
    }

    fn seeded() -> (FakePages, Vec<Project>) {
        let pages = FakePages::new(&["personal", "work"]);
        pages.set(
            "personal",
            PAGE_A,
            "2026-11-01T10:00:00Z",
            "Orbit",
            "# Orbit\n\nThe launch window opens in March.",
        );
        pages.set(
            "personal",
            PAGE_B,
            "2026-11-01T10:00:00Z",
            "Garden",
            "Plant the tulips before the frost; the launch of spring.",
        );
        pages.set(
            "work",
            PAGE_W,
            "2026-11-01T10:00:00Z",
            "Harbor",
            "Berth pricing launch is planned for March.",
        );
        let projects = vec![
            project("orbit", "personal", PAGE_A),
            project("garden", "personal", PAGE_B),
            project("harbor", "work", PAGE_W),
        ];
        (pages, projects)
    }

    #[tokio::test]
    async fn ingest_skips_unchanged_pages_and_reingests_edited_ones() {
        let k = knowledge();
        let (pages, projects) = seeded();
        let r = k.ingest(&projects, &[], &pages).await.unwrap();
        assert_eq!((r.pages, r.upserted, r.unchanged), (3, 3, 0));
        assert_eq!(pages.renders(), 3);

        let r = k.ingest(&projects, &[], &pages).await.unwrap();
        assert_eq!((r.upserted, r.unchanged), (0, 3));
        assert_eq!(pages.renders(), 3, "unchanged pages are not rendered again");

        pages.set(
            "personal",
            PAGE_B,
            "2026-11-02T09:00:00Z",
            "Garden",
            "Plant crocuses instead.",
        );
        let r = k.ingest(&projects, &[], &pages).await.unwrap();
        assert_eq!((r.upserted, r.unchanged), (1, 2));
        assert_eq!(pages.renders.lock().unwrap().last().unwrap(), PAGE_B);
        assert_eq!(
            titles(&k, "crocuses", SearchFilter::default()).await,
            ["Garden"]
        );
        assert!(
            titles(&k, "tulips", SearchFilter::default())
                .await
                .is_empty()
        );

        // A project moved to another id is re-ingested under it.
        let mut moved = projects.clone();
        moved[0].id = "orbit-2".into();
        let r = k.ingest(&moved, &[], &pages).await.unwrap();
        assert_eq!(r.upserted, 1);
        let hits = k
            .search("launch window", 5, SearchFilter::default())
            .await
            .unwrap();
        assert_eq!(hits[0].project.as_deref(), Some("orbit-2"));
    }

    #[tokio::test]
    async fn documents_carry_their_page_and_account() {
        let k = knowledge();
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();
        let hits = k
            .search("window", 5, SearchFilter::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        let h = &hits[0];
        assert_eq!(h.document_id, format!("notion:personal:{PAGE_A}"));
        assert_eq!(h.title, "Orbit");
        assert_eq!(h.project.as_deref(), Some("orbit"));
        assert_eq!(h.source, PROJECT_PAGES);
        assert_eq!(h.account.as_deref(), Some("personal"));
        assert_eq!(
            h.url.as_deref(),
            Some("https://www.notion.so/a000000000004000800000000000000a")
        );
        assert!(h.text.contains("launch window opens in March"));
        assert!(h.score > 0.0);
    }

    #[tokio::test]
    async fn vanished_projects_lose_their_documents() {
        let k = knowledge();
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();

        // Garden left the registry; personal still has projects.
        let r = k.ingest(&projects[..1], &[], &pages).await.unwrap();
        assert_eq!(r.deleted, 1);
        assert!(
            titles(&k, "tulips", SearchFilter::default())
                .await
                .is_empty()
        );
        let state: i64 =
            k.db.conn()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM knowledge_pages WHERE page_id = ?1",
                    [PAGE_B],
                    |r| r.get(0),
                )
                .unwrap();
        assert_eq!(state, 0);
        // Work has no projects this time (discovery failed?): kept.
        assert_eq!(
            titles(&k, "berth", SearchFilter::default()).await,
            ["Harbor"]
        );

        // Once the account is no longer configured, its documents go too.
        let without_work = FakePages::new(&["personal"]);
        without_work.set(
            "personal",
            PAGE_A,
            "2026-11-01T10:00:00Z",
            "Orbit",
            "# Orbit\n\nThe launch window opens in March.",
        );
        let r = k.ingest(&projects[..1], &[], &without_work).await.unwrap();
        assert_eq!((r.deleted, r.unchanged), (1, 1));
        assert!(
            titles(&k, "berth", SearchFilter::default())
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn an_account_discovered_without_projects_loses_its_documents() {
        let k = knowledge();
        let (pages, projects) = seeded();
        let both = ["personal".to_owned(), "work".to_owned()];
        k.ingest(&projects, &both, &pages).await.unwrap();
        let personal_only = &projects[..2];
        assert!(personal_only.iter().all(|p| p.id != "harbor"));

        // Work's discovery failed: its documents stay.
        let r = k.ingest(personal_only, &both[..1], &pages).await.unwrap();
        assert_eq!(r.deleted, 0);
        assert_eq!(
            titles(&k, "berth", SearchFilter::default()).await,
            ["Harbor"]
        );

        // Work answered with no projects at all: they go.
        let r = k.ingest(personal_only, &both, &pages).await.unwrap();
        assert_eq!(r.deleted, 1);
        assert!(
            titles(&k, "berth", SearchFilter::default())
                .await
                .is_empty()
        );
        assert_eq!(
            titles(&k, "tulips", SearchFilter::default()).await.len(),
            1,
            "personal is untouched"
        );
    }

    #[tokio::test]
    async fn trashed_pages_are_deleted_and_failed_reads_keep_the_last_version() {
        let k = knowledge();
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();

        pages.trash("personal", PAGE_B);
        pages.failing.lock().unwrap().insert(PAGE_W.into());
        let r = k.ingest(&projects, &[], &pages).await.unwrap();
        assert_eq!((r.deleted, r.failed, r.unchanged), (1, 1, 1));
        assert!(
            titles(&k, "tulips", SearchFilter::default())
                .await
                .is_empty()
        );
        assert_eq!(
            titles(&k, "berth", SearchFilter::default()).await,
            ["Harbor"]
        );
    }

    #[tokio::test]
    async fn search_filters_by_project_and_account() {
        let k = knowledge();
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();

        let all = titles(&k, "launch", SearchFilter::default()).await;
        assert_eq!(all, ["Garden", "Harbor", "Orbit"]);
        let by_project = SearchFilter {
            project: Some("harbor".into()),
            ..SearchFilter::default()
        };
        assert_eq!(titles(&k, "launch", by_project).await, ["Harbor"]);
        let personal = SearchFilter {
            accounts: Some(vec!["personal".into()]),
            ..SearchFilter::default()
        };
        assert_eq!(titles(&k, "launch", personal).await, ["Garden", "Orbit"]);
        let mismatch = SearchFilter {
            project: Some("harbor".into()),
            accounts: Some(vec!["personal".into()]),
            ..SearchFilter::default()
        };
        assert!(titles(&k, "launch", mismatch).await.is_empty());
        let not_harbor = SearchFilter {
            exclude_projects: vec!["harbor".into()],
            ..SearchFilter::default()
        };
        assert_eq!(titles(&k, "launch", not_harbor).await, ["Garden", "Orbit"]);
        let no_scopes = SearchFilter {
            accounts: Some(vec![]),
            ..SearchFilter::default()
        };
        assert!(titles(&k, "launch", no_scopes).await.is_empty());
        let other_source = SearchFilter {
            sources: vec!["email".into()],
            ..SearchFilter::default()
        };
        assert!(titles(&k, "launch", other_source).await.is_empty());
    }

    #[tokio::test]
    async fn keyword_only_without_an_embedder() {
        let k = knowledge();
        assert!(!k.embedder);
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();
        assert!(!k.backfill().await, "nothing waits without an embedder");
        let s = k.stats().await.unwrap();
        assert_eq!((s.documents, s.embedded, s.space), (3, 0, None));
        assert_eq!(
            titles(&k, "tulips", SearchFilter::default()).await,
            ["Garden"]
        );
    }

    #[tokio::test]
    async fn embeddings_are_backfilled_and_an_unreachable_embedder_is_not_an_error() {
        let db = Db::open_in_memory().unwrap();
        crate::migrate(&db).unwrap();
        let embedder = Arc::new(MockEmbedder::new(64).failing());
        let k = Knowledge::with_embedder(db, Some(embedder.clone()));
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();
        assert_eq!(embedder.calls(), 0, "ingest never waits for the embedder");

        assert!(k.backfill().await, "chunks still wait for vectors");
        // Keyword search still works while the embedder is down.
        assert_eq!(
            titles(&k, "tulips", SearchFilter::default()).await,
            ["Garden"]
        );

        embedder.set_failing(false);
        assert!(!k.backfill().await);
        let s = k.stats().await.unwrap();
        assert_eq!(s.embedded, s.chunks);
        assert_eq!(s.space.as_deref(), Some("mock@64"));
    }

    #[tokio::test]
    async fn backups_with_vector_tables_verify() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("atrium.sqlite");
        let db = Db::open(&path).unwrap();
        crate::migrate(&db).unwrap();
        let k = Knowledge::with_embedder(db, Some(Arc::new(MockEmbedder::new(64))));
        let (pages, projects) = seeded();
        k.ingest(&projects, &[], &pages).await.unwrap();
        assert!(!k.backfill().await);
        drop(k);
        let report = atrium_store::verify(&path).unwrap();
        assert!(
            report
                .migrations
                .contains(&"knowledge/0001_pages".to_string())
        );
    }

    #[tokio::test]
    async fn reads_and_renders_pages_through_the_notion_hub() {
        use atrium_notion::client::ClientOptions;
        use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let mut page: Value = serde_json::from_str(include_str!(
            "../../../connectors/notion/tests/fixtures/page_task.json"
        ))
        .unwrap();
        page["id"] = PAGE_A.into();
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{PAGE_A}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{PAGE_A}/children")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list",
                "results": [
                    { "object": "block", "id": "b1", "type": "heading_2", "has_children": false,
                      "heading_2": { "rich_text": [{ "type": "text", "plain_text": "Scope" }] } },
                    { "object": "block", "id": "b2", "type": "paragraph", "has_children": false,
                      "paragraph": { "rich_text": [{ "type": "text", "plain_text": "Invented quarterly scope notes." }] } }
                ],
                "next_cursor": null,
                "has_more": false
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                read_only: true,
                ..ClientOptions::default()
            },
        );
        let mut connector = NotionConnector::new(NotionOptions::default());
        connector.add_account("personal", client, vec![]);
        let config = Config::from_yaml(
            "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }\n\
             notion: [{ id: personal, token_env: PATH }]",
        )
        .unwrap();
        let db = Db::open_in_memory().unwrap();
        crate::migrate(&db).unwrap();
        let hub =
            crate::notion::Hub::with_connector(config.clone(), connector, db.clone()).unwrap();
        let k = Knowledge::open(db, &config).unwrap();

        let projects = vec![project("quarterly", "personal", PAGE_A)];
        let r = k.ingest(&projects, &[], &hub).await.unwrap();
        assert_eq!(r.upserted, 1);
        let r = k.ingest(&projects, &[], &hub).await.unwrap();
        assert_eq!(r.unchanged, 1, "the second pass only reads the page");

        let hits = k
            .search("quarterly scope", 5, SearchFilter::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Write quarterly report");
        assert_eq!(hits[0].heading, "Scope");
        assert!(hits[0].text.contains("Invented quarterly scope notes."));
    }

    #[tokio::test(start_paused = true)]
    async fn background_job_waits_for_a_registry_refresh_then_ingests() {
        let k = Arc::new(knowledge());
        let (pages, projects) = seeded();
        let pages = Arc::new(pages);
        let registry = Arc::new(RwLock::new(Registry {
            projects,
            ..Registry::default()
        }));
        let job = k.clone().spawn(pages.clone(), registry.clone());

        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(pages.renders(), 0, "the saved registry may be stale");

        registry.write().unwrap().refreshed_at = Some(Utc::now());
        tokio::time::sleep(REFRESH_POLL + FIRST_INGEST_DELAY + Duration::from_secs(1)).await;
        assert_eq!(pages.renders(), 3);

        pages.set(
            "personal",
            PAGE_A,
            "2026-11-03T10:00:00Z",
            "Orbit",
            "Moved to April.",
        );
        tokio::time::sleep(INGEST_EVERY).await;
        assert_eq!(pages.renders(), 4);
        job.abort();
    }

    #[test]
    fn account_is_parsed_from_document_ids() {
        assert_eq!(
            account_of(&document_id("work", PAGE_A)).as_deref(),
            Some("work")
        );
        assert_eq!(account_of("markdown:notes/a.md"), None);
    }
}
