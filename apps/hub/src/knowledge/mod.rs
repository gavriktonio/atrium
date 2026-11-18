//! The knowledge base on the hub (ADR 0040): Notion pages and databases of
//! every knowledge source, rendered to Markdown and indexed in `atrium_kb`
//! (FTS5 + sqlite-vec, in the hub's own database), so agents can search,
//! read and list them.
//!
//! - [`crawl`]: sources (project pages, `kb.sources`, Knowledge sources
//!   databases) and the recursive crawl, full or incremental.
//! - [`source`]: what the crawl reads from Notion ([`NotionPages`]).
//! - [`read`]: the read API (search with filters, one document, listings,
//!   sources) that operations expose.
//! - [`status`]: each Knowledge sources row's status text, written back
//!   through the outbox.
//! - [`state`]: the crawl's bookkeeping tables.
//! - [`write`]: knowledge writes (new pages and rows, appends, edits, moves, trash)
//!   through the outbox, re-indexed right after.
//!
//! A full crawl runs shortly after the first registry refresh and then
//! every [`FULL_EVERY`]; a cheap incremental pass every
//! [`INCREMENTAL_EVERY`] picks up edited and new pages. Documents are
//! upserted keyword-only, then embedded in one backfill: the embedders
//! (Mac, PC) are often unreachable, which is logged and retried while
//! keyword search keeps working. Each document carries its account, so
//! every read can be limited to the accounts a token may read.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use anyhow::Context;
use atrium_core::config::{Config, KbSource, parse_notion_ref};
use atrium_kb::Kb;
use atrium_notion::content::RenderLimits;
use atrium_store::outbox::Outbox;
use atrium_store::{Db, Migration};
use chrono::Utc;
use clap::Subcommand;

use crate::db;
use crate::registry::Registry;

pub mod crawl;
#[cfg(test)]
pub(crate) mod fake;
pub mod read;
pub mod source;
pub mod state;
pub mod status;
#[cfg(test)]
mod tests;
pub mod write;

pub use crawl::{CrawlReport, MAX_DEPTH, MAX_PAGES, SourceSpec};
pub use read::{DocumentQuery, NoSuchSection, ReadScope, RefreshScope};
pub use source::{NotionKnowledge, NotionPages};

pub const MIGRATIONS: &[Migration] = state::MIGRATIONS;

/// Source (`kb_documents.source`) of every Notion knowledge document.
pub const NOTION_SOURCE: &str = "notion";
/// The source documents had before ADR 0040 (project pages only); they
/// become [`NOTION_SOURCE`] documents when crawled again.
pub const PROJECT_PAGES: &str = "notion-project-pages";

/// How often every source is crawled in full (moves and removals).
pub const FULL_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often edited and new pages are picked up.
pub const INCREMENTAL_EVERY: Duration = Duration::from_secs(5 * 60);
/// How often embedding is retried while some chunks have no vector.
const BACKFILL_EVERY: Duration = Duration::from_secs(15 * 60);
/// Pause after the first registry refresh before the first crawl.
const FIRST_INGEST_DELAY: Duration = Duration::from_secs(30);
/// How often the loop looks for the first registry refresh.
const REFRESH_POLL: Duration = Duration::from_secs(10);

/// What a running hub gives the knowledge base, for
/// [`Knowledge::refresh`] and [`Knowledge::reindex_page`].
struct Runtime {
    notion: Arc<dyn NotionPages>,
    registry: Arc<RwLock<Registry>>,
}

pub struct Knowledge {
    /// With the embedder: search and backfill.
    kb: Kb,
    /// Keyword-only: ingestion, so a sleeping embedder never slows it down.
    ingest_kb: Kb,
    db: Db,
    outbox: Outbox,
    embedder: bool,
    limits: RenderLimits,
    /// Crawl limits: levels below a root, documents per source.
    max: (usize, usize),
    /// `kb.sources` of the config.
    sources: Vec<KbSource>,
    /// Databases never crawled: calendar control databases and the
    /// Knowledge sources databases (`notion:<account>/<id>` refs).
    skip_refs: Vec<String>,
    runtime: OnceLock<Runtime>,
    /// What writes knowledge to Notion ([`write`]).
    writer: OnceLock<Arc<dyn write::NotionWrites>>,
    /// One crawl at a time.
    crawling: tokio::sync::Mutex<()>,
}

fn skip_refs(config: &Config) -> Vec<String> {
    let mut refs = Vec::new();
    if let Some(kb) = &config.kb {
        refs.extend(kb.sources.iter().filter_map(|s| s.database.clone()));
    }
    if let Some(c) = &config.calendars {
        refs.extend(
            c.series
                .iter()
                .flat_map(|s| [s.database.clone(), s.calendar.clone()]),
        );
        for x in &c.connections {
            refs.push(x.database.clone());
            refs.extend(x.calendars.iter().cloned());
        }
    }
    if let Some(t) = &config.time_tracking {
        for d in [&t.entries, &t.projects, &t.summaries] {
            refs.push(format!("notion:{}/{d}", t.notion_account));
        }
    }
    refs.retain(|r| parse_notion_ref(r).is_some());
    refs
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
            outbox: Outbox::new(db.clone()),
            db,
            limits: RenderLimits::default(),
            max: (MAX_DEPTH, MAX_PAGES),
            sources: config
                .kb
                .as_ref()
                .map(|k| k.sources.clone())
                .unwrap_or_default(),
            skip_refs: skip_refs(config),
            runtime: OnceLock::new(),
            writer: OnceLock::new(),
            crawling: tokio::sync::Mutex::new(()),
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
            outbox: Outbox::new(db.clone()),
            db,
            limits: RenderLimits::default(),
            max: (MAX_DEPTH, MAX_PAGES),
            sources: Vec::new(),
            skip_refs: Vec::new(),
            runtime: OnceLock::new(),
            writer: OnceLock::new(),
            crawling: tokio::sync::Mutex::new(()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_sources(mut self, sources: Vec<KbSource>) -> Self {
        self.skip_refs
            .extend(sources.iter().filter_map(|s| s.database.clone()));
        self.sources = sources;
        self
    }

    /// Hands the knowledge base what a running hub has, so
    /// [`Self::refresh`] and [`Self::reindex_page`] can reach Notion.
    /// Only the first call counts.
    pub fn attach(&self, notion: Arc<dyn NotionPages>, registry: Arc<RwLock<Registry>>) {
        let _ = self.runtime.set(Runtime { notion, registry });
    }

    /// Whether [`Self::attach`] was called, so refresh can reach Notion.
    pub fn is_attached(&self) -> bool {
        self.runtime.get().is_some()
    }

    fn runtime(&self) -> anyhow::Result<(Arc<dyn NotionPages>, Registry)> {
        let rt = self
            .runtime
            .get()
            .context("the knowledge base is not connected to Notion")?;
        Ok((rt.notion.clone(), read(&rt.registry).clone()))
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

    async fn stored_body(&self, doc: &str) -> Option<String> {
        self.ingest_kb
            .get_document(doc)
            .await
            .ok()
            .flatten()
            .and_then(|d| d.body)
    }

    async fn has_document(&self, doc: &str) -> anyhow::Result<bool> {
        Ok(self.ingest_kb.get_document(doc).await?.is_some())
    }

    async fn load(&self) -> anyhow::Result<(state::Nodes, Vec<state::SourceRow>)> {
        let db = self.db.clone();
        db::blocking(move || Ok((state::load_nodes(&db)?, state::load_sources(&db)?))).await
    }

    // ---- Crawls ----

    /// Crawls every source in full: gathers the sources, crawls them,
    /// deletes what is no longer reached (where that is safe), records
    /// each source's state and queues the status texts of Knowledge
    /// sources rows. `registry` gives the project pages and the databases
    /// to skip.
    pub async fn crawl(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
    ) -> anyhow::Result<CrawlReport> {
        let _one = self.crawling.lock().await;
        self.crawl_locked(registry, notion, None).await
    }

    /// [`Self::crawl`] of some sources only (by [`SourceSpec::id`]):
    /// documents of other sources are left alone.
    pub async fn crawl_sources(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
        ids: &[String],
    ) -> anyhow::Result<CrawlReport> {
        let _one = self.crawling.lock().await;
        self.crawl_locked(registry, notion, Some(ids.to_vec()))
            .await
    }

    async fn crawl_locked(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
        only: Option<Vec<String>>,
    ) -> anyhow::Result<CrawlReport> {
        let started = Utc::now();
        let (nodes, stored) = self.load().await?;
        let mode = if only.is_some() {
            crawl::Mode::Subset
        } else {
            crawl::Mode::Full
        };
        let mut run = crawl::Run::new(self, notion, registry, mode, nodes);
        if let Some(ids) = &only {
            run = run.only(ids.iter().cloned());
        }
        run.gather(&stored).await;
        run.crawl_sources().await;
        run.finish(true).await?;
        let rows = run.source_rows(&stored);
        let (db, saved, prune) = (self.db.clone(), rows.clone(), only.is_none());
        let accounts: BTreeSet<String> = run.specs.iter().map(|s| s.account.clone()).collect();
        db::blocking(move || -> anyhow::Result<()> {
            state::save_sources(&db, &saved, prune)?;
            if prune {
                for a in &accounts {
                    if state::cursor(&db, a)?.is_none_or(|c| c < started) {
                        state::set_cursor(&db, a, started)?;
                    }
                }
            }
            Ok(())
        })
        .await?;
        let mut report = std::mem::take(&mut run.report);
        report.limited = run.runs.values().filter(|r| r.limit.is_some()).count();
        report.statuses = self.write_statuses(notion, &run.specs, &rows).await;
        Ok(report)
    }

    /// The cheap pass: rows of known databases and pages edited since the
    /// last pass, new pages under known ones, and sources whose row in a
    /// Knowledge sources database changed (crawled right after). Accounts
    /// that have had no full crawl yet are left out.
    pub async fn incremental(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
    ) -> anyhow::Result<CrawlReport> {
        let one = self.crawling.lock().await;
        let (nodes, stored) = self.load().await?;
        let specs: Vec<SourceSpec> = stored
            .iter()
            .filter_map(|s| serde_json::from_str(&s.spec).ok())
            .collect();
        let accounts: BTreeSet<String> = stored.iter().map(|s| s.account.clone()).collect();
        let mut run = crawl::Run::new(self, notion, registry, crawl::Mode::Incremental, nodes);
        run.set_specs(specs.clone());
        let mut changed = Vec::new();
        let mut advanced = Vec::new();
        for account in accounts {
            let db = self.db.clone();
            let a = account.clone();
            let Some(cursor) = db::blocking(move || state::cursor(&db, &a)).await? else {
                continue;
            };
            let started = Utc::now();
            for r in self.sources.iter().filter_map(|s| s.database.as_deref()) {
                let Some((acc, ds)) = parse_notion_ref(r) else {
                    continue;
                };
                if acc != account {
                    continue;
                }
                let since = cursor - chrono::Duration::minutes(2);
                match notion
                    .rows(acc, &atrium_notion::schema::normalize_id(ds), Some(since))
                    .await
                {
                    Ok(rows) => {
                        for row in &rows {
                            let spec = crawl::source_from_row(acc, r, row, registry);
                            let before = specs.iter().find(|s| s.id == spec.id);
                            if before.is_none_or(|b| b.digest() != spec.digest()) {
                                changed.push(spec.id);
                            }
                        }
                    }
                    Err(e) => {
                        tracing::info!(database = %r, error = %format!("{e:#}"), "kb: cannot read a Knowledge sources database")
                    }
                }
            }
            match run.incremental(&account, cursor).await {
                Ok(()) => advanced.push((account, started)),
                Err(e) => {
                    tracing::info!(%account, error = %format!("{e:#}"), "kb: incremental pass failed; trying again next time")
                }
            }
        }
        run.finish(false).await?;
        let db = self.db.clone();
        db::blocking(move || -> anyhow::Result<()> {
            for (a, t) in &advanced {
                state::set_cursor(&db, a, *t)?;
            }
            Ok(())
        })
        .await?;
        let mut report = std::mem::take(&mut run.report);
        drop(run);
        drop(one);
        if !changed.is_empty() {
            tracing::info!(sources = ?changed, "kb: Knowledge sources rows changed; crawling them");
            let more = self.crawl_sources(registry, notion, &changed).await?;
            report.sources += more.sources;
            report.documents += more.documents;
            report.rendered += more.rendered;
            report.unchanged += more.unchanged;
            report.deleted += more.deleted;
            report.failed += more.failed;
            report.statuses += more.statuses;
        }
        Ok(report)
    }

    /// Re-reads one Notion page now and indexes it: a known document is
    /// re-rendered in place; a new page is placed under its parent page
    /// (or as a row of its database) when that is part of a source. For
    /// writes (ADR 0040): call it right after a page was created or
    /// changed. Returns the document id, or `None` when the page belongs
    /// to no source (or was trashed: its document is then deleted).
    pub async fn reindex_page(
        &self,
        account: &str,
        page_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let (notion, registry) = self.runtime()?;
        self.reindex_with(&registry, notion.as_ref(), account, page_id)
            .await
    }

    /// [`Self::reindex_page`] with an explicit registry and Notion.
    pub async fn reindex_with(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
        account: &str,
        page_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let _one = self.crawling.lock().await;
        let (nodes, stored) = self.load().await?;
        let mut run = crawl::Run::new(self, notion, registry, crawl::Mode::Incremental, nodes);
        run.set_specs(
            stored
                .iter()
                .filter_map(|s| serde_json::from_str(&s.spec).ok())
                .collect(),
        );
        let doc = run.one_page(account, page_id).await?;
        run.finish(false).await?;
        Ok(doc)
    }

    /// "Refresh now": the whole knowledge base (a full crawl), one source,
    /// or one document (re-rendered even if Notion says it is unchanged).
    pub async fn refresh(&self, what: RefreshScope) -> anyhow::Result<CrawlReport> {
        let (notion, registry) = self.runtime()?;
        self.refresh_with(&registry, notion.as_ref(), what).await
    }

    /// [`Self::refresh`] with an explicit registry and Notion.
    pub async fn refresh_with(
        &self,
        registry: &Registry,
        notion: &dyn NotionPages,
        what: RefreshScope,
    ) -> anyhow::Result<CrawlReport> {
        match what {
            RefreshScope::All => self.crawl(registry, notion).await,
            RefreshScope::Source(id) => self.crawl_sources(registry, notion, &[id]).await,
            RefreshScope::Sources(ids) => self.crawl_sources(registry, notion, &ids).await,
            RefreshScope::Document(id) => {
                let d = self
                    .ingest_kb
                    .get_document(&id)
                    .await?
                    .with_context(|| format!("no knowledge document {id:?}"))?;
                let (Some(account), Some(page)) = (d.meta.account, d.meta.page_id) else {
                    anyhow::bail!("document {id:?} is not from Notion");
                };
                let done = self.reindex_with(registry, notion, &account, &page).await?;
                Ok(CrawlReport {
                    documents: usize::from(done.is_some()),
                    ..CrawlReport::default()
                })
            }
        }
    }

    // ---- Background ----

    async fn full_pass(&self, notion: &dyn NotionPages, registry: &RwLock<Registry>) {
        let reg = read(registry).clone();
        match self.crawl(&reg, notion).await {
            Ok(r) => tracing::info!(
                sources = r.sources,
                documents = r.documents,
                rendered = r.rendered,
                unchanged = r.unchanged,
                deleted = r.deleted,
                failed = r.failed,
                limited = r.limited,
                "kb: knowledge sources crawled"
            ),
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "kb: crawl failed"),
        }
    }

    async fn incremental_pass(&self, notion: &dyn NotionPages, registry: &RwLock<Registry>) {
        let reg = read(registry).clone();
        match self.incremental(&reg, notion).await {
            Ok(r) if r.rendered + r.deleted > 0 => tracing::info!(
                rendered = r.rendered,
                deleted = r.deleted,
                "kb: edited pages picked up"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "kb: incremental pass failed"),
        }
    }

    /// The background job: waits for the first registry refresh of this
    /// run (the saved snapshot may be stale), crawls shortly after and then
    /// every [`FULL_EVERY`], runs the incremental pass every
    /// [`INCREMENTAL_EVERY`] in between, and retries embedding every
    /// [`BACKFILL_EVERY`] while chunks have no vector. Also attaches the
    /// runtime ([`Self::attach`]).
    pub fn spawn(
        self: Arc<Self>,
        notion: Arc<dyn NotionPages>,
        registry: Arc<RwLock<Registry>>,
    ) -> tokio::task::JoinHandle<()> {
        self.attach(notion.clone(), registry.clone());
        tokio::spawn(async move {
            let saved = read(&registry).refreshed_at;
            while read(&registry).refreshed_at == saved {
                tokio::time::sleep(REFRESH_POLL).await;
            }
            tokio::time::sleep(FIRST_INGEST_DELAY).await;
            let mut next_backfill = tokio::time::Instant::now();
            loop {
                self.full_pass(notion.as_ref(), &registry).await;
                let next_full = tokio::time::Instant::now() + FULL_EVERY;
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= next_backfill {
                        next_backfill = if self.backfill().await {
                            now + BACKFILL_EVERY
                        } else {
                            // Nothing waits; look again after the next pass.
                            now + INCREMENTAL_EVERY
                        };
                    }
                    let wake = (now + INCREMENTAL_EVERY).min(next_full);
                    tokio::time::sleep_until(wake).await;
                    if tokio::time::Instant::now() >= next_full {
                        break;
                    }
                    self.incremental_pass(notion.as_ref(), &registry).await;
                }
            }
        })
    }

    // ---- CLI ----

    /// `atrium-hub kb ...`.
    pub async fn run(
        &self,
        cmd: KbCommand,
        config: &Config,
        config_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        match cmd {
            KbCommand::Ingest { refresh } => {
                let hub = Arc::new(crate::notion::Hub::open(
                    config.clone(),
                    config_path,
                    self.db.clone(),
                )?);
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
                let notion = NotionKnowledge::new(hub);
                let r = self.crawl(&registry, &notion).await?;
                println!(
                    "{} sources, {} documents: {} rendered, {} unchanged, {} deleted, {} failed, {} truncated, {} sources at a limit, {} statuses queued",
                    r.sources,
                    r.documents,
                    r.rendered,
                    r.unchanged,
                    r.deleted,
                    r.failed,
                    r.truncated,
                    r.limited,
                    r.statuses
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
                source,
                path,
                property,
            } => {
                let scope = ReadScope {
                    accounts: (!account.is_empty()).then_some(account),
                    exclude_projects: Vec::new(),
                };
                let filter = DocumentQuery {
                    project,
                    sources: source,
                    path_prefix: path,
                    properties: parse_properties(&property),
                    ..DocumentQuery::default()
                };
                let hits = self
                    .search_documents(&query, limit, &scope, &filter)
                    .await?;
                for (i, h) in hits.iter().enumerate() {
                    println!(
                        "{:>2}. {:.4}  {}  [{}{}]",
                        i + 1,
                        h.score,
                        if h.path.is_empty() {
                            h.title.clone()
                        } else {
                            h.path.join(" > ")
                        },
                        h.source_name
                            .as_deref()
                            .or(h.project.as_deref())
                            .unwrap_or("-"),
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
            KbCommand::Sources => {
                for s in self.list_sources(&ReadScope::default()).await? {
                    println!(
                        "{}  {}  [{} · {} · {}]  {} documents{}",
                        s.state,
                        s.name,
                        s.origin.as_str(),
                        s.account,
                        s.root_kind.as_deref().unwrap_or("?"),
                        s.documents,
                        s.last_crawl
                            .map(|t| format!(", crawled {}", t.format("%Y-%m-%d %H:%M")))
                            .unwrap_or_default()
                    );
                    if let Some(m) = &s.message {
                        println!("    {m}");
                    }
                    if let Some(l) = &s.limit {
                        println!("    {l}");
                    }
                }
            }
            KbCommand::Get { reference, section } => {
                match self
                    .get_document(&reference, section.as_deref(), &ReadScope::default())
                    .await?
                {
                    None => anyhow::bail!("no knowledge document {reference:?}"),
                    Some(d) => {
                        let s = &d.summary;
                        println!("{}  ({})", s.path.join(" > "), s.id);
                        if let Some(u) = &s.url {
                            println!("{u}");
                        }
                        println!(
                            "source: {}  kind: {}",
                            s.source_name.as_deref().unwrap_or("-"),
                            s.kind.as_deref().unwrap_or("-")
                        );
                        for (k, v) in &s.properties {
                            println!("{k}: {}", v.join(", "));
                        }
                        if let Some(p) = &d.parent {
                            println!("parent: {} ({})", p.title, p.id);
                        }
                        for c in &d.children {
                            println!("child: {} ({})", c.title, c.id);
                        }
                        println!("\n{}", d.markdown);
                    }
                }
            }
            KbCommand::List {
                source,
                path,
                parent,
                property,
                offset,
                limit,
            } => {
                let filter = DocumentQuery {
                    sources: source,
                    path_prefix: path,
                    parent,
                    properties: parse_properties(&property),
                    ..DocumentQuery::default()
                };
                let l = self
                    .list_documents(&ReadScope::default(), &filter, offset, limit)
                    .await?;
                for d in &l.documents {
                    println!("{}  ({})", d.path.join(" > "), d.id);
                }
                println!(
                    "{} of {} documents{}",
                    l.documents.len(),
                    l.total,
                    l.next_offset
                        .map(|n| format!("; next: --offset {n}"))
                        .unwrap_or_default()
                );
            }
            KbCommand::Refresh {
                source,
                document,
                page,
            } => {
                let hub = Arc::new(crate::notion::Hub::open(
                    config.clone(),
                    config_path,
                    self.db.clone(),
                )?);
                let registry = Registry::load(&self.db)?.unwrap_or_default();
                self.attach(
                    Arc::new(NotionKnowledge::new(hub)),
                    Arc::new(RwLock::new(registry)),
                );
                if let Some(p) = page {
                    let (account, id) = p
                        .split_once(':')
                        .context("--page takes <account>:<page id or URL>")?;
                    let id = atrium_notion::knowledge::notion_id(id)
                        .context("--page: no Notion page id found")?;
                    match self.reindex_page(account, &id).await? {
                        Some(doc) => println!("indexed {doc}"),
                        None => println!("that page belongs to no knowledge source"),
                    }
                } else {
                    let what = match (source, document) {
                        (Some(s), _) => RefreshScope::Source(s),
                        (None, Some(d)) => RefreshScope::Document(d),
                        (None, None) => RefreshScope::All,
                    };
                    let r = self.refresh(what).await?;
                    println!(
                        "{} documents: {} rendered, {} unchanged, {} deleted, {} failed",
                        r.documents, r.rendered, r.unchanged, r.deleted, r.failed
                    );
                }
            }
            KbCommand::Stats => print_stats(&self.stats().await?),
        }
        Ok(())
    }
}

/// `Name=Value` pairs.
fn parse_properties(props: &[String]) -> Vec<(String, String)> {
    props
        .iter()
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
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
    /// Crawl every knowledge source once and print a report.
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
        /// Only these sources, by id (repeatable; see `kb sources`).
        #[arg(long)]
        source: Vec<String>,
        /// Only documents under this path, e.g. `Wiki > Infra`.
        #[arg(long)]
        path: Option<String>,
        /// Property equality, e.g. `Status=Accepted` (repeatable).
        #[arg(long)]
        property: Vec<String>,
    },
    /// The knowledge sources, their state and document counts.
    Sources,
    /// One document: by id, Notion URL or page id.
    Get {
        reference: String,
        /// Only the section under this heading.
        #[arg(long)]
        section: Option<String>,
    },
    /// Documents, in path order.
    List {
        /// Only these sources, by id (repeatable).
        #[arg(long)]
        source: Vec<String>,
        /// Only documents under this path, e.g. `Wiki > Infra`.
        #[arg(long)]
        path: Option<String>,
        /// Only the children of this document id.
        #[arg(long)]
        parent: Option<String>,
        /// Property equality, e.g. `Status=Accepted` (repeatable).
        #[arg(long)]
        property: Vec<String>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Crawl now: everything, one source, one document, or one page
    /// (`<account>:<page id or URL>`, placed under its parent if new).
    Refresh {
        #[arg(long)]
        source: Option<String>,
        #[arg(long, conflicts_with = "source")]
        document: Option<String>,
        #[arg(long, conflicts_with_all = ["source", "document"])]
        page: Option<String>,
    },
    /// Documents, chunks and embedded chunks.
    Stats,
}

pub(crate) fn document_id(account: &str, page_id: &str) -> String {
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
