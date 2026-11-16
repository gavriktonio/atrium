//! Background sync of tasks from every mapped data source into the local
//! cache ([`crate::tasks::Cache`]). Read-only: it never writes to Notion, so
//! read-only accounts are synced too.
//!
//! Each pass visits every container. Incremental passes fetch pages edited
//! since the stored cursor. Notion's queries never return pages that were
//! deleted, trashed, unshared or moved away, so a container gets a full
//! sync (complete inventory; cached tasks it did not see are deleted) when
//! it has no cursor, every [`FULL_RESYNC`], and when the people/project
//! directory changed since its last full sync (assignees and projects are
//! resolved through it when a task is read).
//!
//! Pages are applied one result page at a time, so memory stays flat. Cache
//! writes run off the async runtime ([`crate::db`]).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use atrium_core::api::{HubEvent, database_ref};
use atrium_core::connector::{Connector, Cursor, TaskChanges, TaskSource};
use atrium_core::model::ContainerRef;
use atrium_notion::NotionConnector;
use chrono::{DateTime, Utc};

use crate::db;
use crate::events::Bus;
use crate::registry::Registry;
use crate::tasks::{Cache, Fields, PrefixWant};

/// Pause between two passes.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(60);

/// How often each container gets a full sync, the only way removals are
/// seen. A full sync of a data source costs one request per 100 pages.
pub const FULL_RESYNC: chrono::TimeDelta = chrono::TimeDelta::hours(1);

/// Called with each batch of changes; an error stops the container's sync.
pub type OnBatch<'a> = dyn FnMut(TaskChanges) -> atrium_core::Result<()> + Send + 'a;

/// What the sync needs from a task source.
#[async_trait]
pub trait Source: Send + Sync {
    /// The connector id of the containers below (`notion`).
    fn connector_id(&self) -> String;
    async fn containers(&self) -> atrium_core::Result<Vec<ContainerRef>>;
    /// Changes since `cursor` (`None` = complete inventory), batch by batch.
    /// Returns the final cursor.
    async fn changes(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
        on_batch: &mut OnBatch<'_>,
    ) -> atrium_core::Result<Cursor>;
    /// Whether the container's mapping has an assignee field.
    async fn maps_assignee(&self, container: &ContainerRef) -> atrium_core::Result<bool>;
    /// The container's status options and properties, if the source has them.
    async fn fields(&self, _container: &ContainerRef) -> atrium_core::Result<Option<Fields>> {
        Ok(None)
    }
    /// Forgets cached knowledge of a container after an error (e.g. its
    /// schema), so the next pass starts fresh.
    fn reset(&self, _container: &ContainerRef) {}
}

#[async_trait]
impl Source for NotionConnector {
    fn connector_id(&self) -> String {
        self.manifest().id
    }

    async fn containers(&self) -> atrium_core::Result<Vec<ContainerRef>> {
        self.task_containers().await
    }

    async fn changes(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
        on_batch: &mut OnBatch<'_>,
    ) -> atrium_core::Result<Cursor> {
        self.task_changes_paged(container, cursor, on_batch).await
    }

    async fn maps_assignee(&self, container: &ContainerRef) -> atrium_core::Result<bool> {
        Ok(self.mapper(container).await?.maps_assignee())
    }

    async fn fields(&self, container: &ContainerRef) -> atrium_core::Result<Option<Fields>> {
        let m = self.mapper(container).await?;
        Ok(Some(Fields {
            statuses: m.statuses(),
            properties: m.properties_info(),
        }))
    }

    fn reset(&self, container: &ContainerRef) {
        // A renamed or retyped property makes the cached schema fail every
        // read; fetch it again next time.
        self.invalidate_schema(container);
    }
}

/// Fingerprint of the directory used to resolve people and projects. Only
/// compared for equality; a new build may hash differently, which costs one
/// extra full sync.
pub fn directory_fingerprint(reg: &Registry) -> String {
    let dir = reg.directory();
    let mut h = DefaultHasher::new();
    serde_json::to_string(&(&dir.people, &dir.projects))
        .unwrap_or_default()
        .hash(&mut h);
    format!("{:016x}", h.finish())
}

/// What one pass did to one container.
#[derive(Debug)]
pub struct ContainerReport {
    pub container: ContainerRef,
    pub full: bool,
    pub upserted: usize,
    /// Trashed pages, plus pages a full sync no longer found.
    pub removed: usize,
    /// Cached tasks that actually changed (added, edited or removed).
    pub changed: usize,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct PassReport {
    pub containers: Vec<ContainerReport>,
    /// Containers dropped from the cache because they are no longer mapped.
    pub dropped: Vec<ContainerRef>,
    /// The pass could not run at all (e.g. listing containers failed).
    pub error: Option<String>,
}

impl PassReport {
    pub fn failed(&self) -> usize {
        self.containers.iter().filter(|c| c.error.is_some()).count()
            + usize::from(self.error.is_some())
    }

    pub fn print(&self) {
        if let Some(e) = &self.error {
            eprintln!("sync failed: {e}");
        }
        for r in &self.containers {
            let c = &r.container;
            let name = format!("{}:{}/{}", c.connector, c.account, c.container_id);
            match &r.error {
                None => println!(
                    "ok     {name}  {}  +{} -{}",
                    if r.full { "full" } else { "incr" },
                    r.upserted,
                    r.removed
                ),
                Some(e) => println!("error  {name}  {e}"),
            }
        }
        for c in &self.dropped {
            println!(
                "dropped  {}:{}/{} (no longer mapped)",
                c.connector, c.account, c.container_id
            );
        }
    }

    fn log(&self) {
        if let Some(e) = &self.error {
            tracing::warn!(error = %e, "task sync pass failed");
        }
        for r in &self.containers {
            let c = &r.container;
            match &r.error {
                None if r.upserted > 0 || r.removed > 0 || r.full => tracing::info!(
                    account = %c.account, container = %c.container_id, full = r.full,
                    upserted = r.upserted, removed = r.removed, "tasks synced"
                ),
                None => {}
                Some(e) => tracing::warn!(
                    account = %c.account, container = %c.container_id, error = %e,
                    "task sync failed"
                ),
            }
        }
        for c in &self.dropped {
            tracing::info!(account = %c.account, container = %c.container_id, "dropped unmapped container");
        }
    }

    /// One `task.changed` per database whose cached tasks changed.
    pub fn changed_events(&self) -> Vec<HubEvent> {
        let changed = self
            .containers
            .iter()
            .filter(|r| r.error.is_none() && r.changed > 0)
            .map(|r| &r.container);
        changed
            .chain(&self.dropped)
            .map(|c| HubEvent::TaskChanged {
                account: c.account.clone(),
                database: database_ref(c),
                task: None,
            })
            .collect()
    }
}

/// One sync pass over every container of `source`. Never fails: errors are
/// logged into the report and stored in each container's sync state.
/// `directory` is the [`directory_fingerprint`] of the directory the source
/// resolves people with now.
pub async fn pass(
    source: &dyn Source,
    cache: &Cache,
    directory: &str,
    now: DateTime<Utc>,
) -> PassReport {
    let mut report = PassReport::default();
    let containers = match source.containers().await {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(e.to_string());
            return report;
        }
    };
    let (store, connector, keep) = (cache.clone(), source.connector_id(), containers.clone());
    match db::blocking(move || store.retain_containers(&connector, &keep)).await {
        Ok(dropped) => report.dropped = dropped,
        Err(e) => report.error = Some(format!("dropping unmapped containers: {e}")),
    }
    for c in containers {
        let r = sync_container(source, cache, &c, directory, now).await;
        if let Some(e) = r.error.clone() {
            let (store, c) = (cache.clone(), c.clone());
            if let Err(e) = db::blocking(move || store.record_error(&c, &e, now)).await {
                tracing::error!(error = %e, "cannot record a sync error");
            }
        }
        report.containers.push(r);
    }
    report
}

async fn sync_container(
    source: &dyn Source,
    cache: &Cache,
    c: &ContainerRef,
    directory: &str,
    now: DateTime<Utc>,
) -> ContainerReport {
    let mut r = ContainerReport {
        container: c.clone(),
        full: false,
        upserted: 0,
        removed: 0,
        changed: 0,
        error: None,
    };
    if let Err(e) = sync_into(source, cache, c, directory, now, &mut r).await {
        if matches!(
            e.downcast_ref::<atrium_core::Error>(),
            Some(atrium_core::Error::Mapping(_))
        ) {
            source.reset(c);
        }
        r.error = Some(format!("{e:#}"));
    }
    r
}

async fn sync_into(
    source: &dyn Source,
    cache: &Cache,
    c: &ContainerRef,
    directory: &str,
    now: DateTime<Utc>,
    r: &mut ContainerReport,
) -> anyhow::Result<()> {
    let (store, container) = (cache.clone(), c.clone());
    let (state, mark) = db::blocking(move || -> anyhow::Result<_> {
        Ok((store.state(&container)?, store.mark()?))
    })
    .await?;
    let cursor = state.as_ref().and_then(|s| s.cursor.clone());
    let full_due = state.as_ref().is_none_or(|s| {
        s.directory.as_deref() != Some(directory)
            || s.last_full_sync_at.is_none_or(|t| now - t >= FULL_RESYNC)
    });
    r.full = cursor.is_none() || full_due;
    let (mut upserted, mut removed, mut changed) = (0, 0, 0);
    // Called synchronously by the connector between its requests.
    let mut on_batch = |batch: TaskChanges| {
        upserted += batch.upserted.len();
        removed += batch.removed.len();
        changed += db::in_place(|| cache.apply(c, &batch, mark))
            .map_err(|e| atrium_core::Error::Unavailable(format!("task cache: {e:#}")))?;
        Ok(())
    };
    let since = if r.full { None } else { cursor.as_ref() };
    let result = source.changes(c, since, &mut on_batch).await;
    (r.upserted, r.removed, r.changed) = (upserted, removed, changed);
    result?;
    let maps_assignee = source.maps_assignee(c).await?;
    if let Some(fields) = source.fields(c).await? {
        let (store, container) = (cache.clone(), c.clone());
        db::blocking(move || store.set_fields(&container, &fields)).await?;
    }
    let (store, container, directory) = (cache.clone(), c.clone(), directory.to_owned());
    if r.full {
        let gone = db::blocking(move || {
            store.finish_full(&container, maps_assignee, mark, &directory, now)
        })
        .await?;
        r.removed += gone;
        r.changed += gone;
    } else {
        db::blocking(move || store.finish_incremental(&container, maps_assignee, now)).await?;
    }
    Ok(())
}

/// Every database in `reg`, writable and read-only, as a [`PrefixWant`],
/// with the prefix `explicit` says its mapping asks for.
pub fn prefix_wants(
    reg: &Registry,
    explicit: impl Fn(&ContainerRef) -> Option<String>,
) -> Vec<PrefixWant> {
    reg.targets
        .iter()
        .chain(&reg.read_only)
        .map(|t| PrefixWant {
            container: t.container.clone(),
            name: t.name.clone(),
            explicit: explicit(&t.container),
        })
        .collect()
}

/// Gives every database in `wants` a key prefix (see
/// [`Cache::ensure_prefixes`]) and logs any problem. A database missing
/// from a stale registry gets its prefix on a later pass.
pub async fn assign_prefixes(cache: &Cache, wants: Vec<PrefixWant>) {
    let store = cache.clone();
    match db::blocking(move || store.ensure_prefixes(&wants)).await {
        Ok(problems) => {
            for p in problems {
                tracing::error!("task keys: {p}");
            }
        }
        Err(e) => tracing::error!(error = %e, "cannot assign task key prefixes"),
    }
}

/// Syncs every [`SYNC_INTERVAL`] until the task is aborted, announcing
/// databases whose tasks changed on `events`. Each write to the cache is one
/// transaction, so aborting between awaits never leaves it half-applied.
pub async fn run(
    hub: Arc<crate::notion::Hub>,
    cache: Cache,
    registry: Arc<RwLock<Registry>>,
    events: Bus,
) {
    loop {
        let (directory, wants) = match registry.read() {
            Ok(reg) => (
                directory_fingerprint(&reg),
                prefix_wants(&reg, |c| hub.connector().key_prefix(c)),
            ),
            Err(_) => (String::new(), Vec::new()),
        };
        assign_prefixes(&cache, wants).await;
        let report = pass(hub.connector(), &cache, &directory, Utc::now()).await;
        report.log();
        for e in report.changed_events() {
            events.emit(e);
        }
        tokio::time::sleep(SYNC_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::TaskFilter;
    use crate::tasks::tests::{cache, container, task};
    use atrium_core::model::{SourceRef, Task};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A source with a fixed inventory per container; `None` = that
    /// container fails.
    #[derive(Default)]
    struct Fake {
        inventory: Mutex<HashMap<String, Option<Vec<Task>>>>,
        no_assignee: Vec<String>,
        calls: Mutex<Vec<(String, Option<Cursor>)>>,
        resets: Mutex<Vec<String>>,
        error: Option<atrium_core::Error>,
    }

    impl Fake {
        fn set(&self, id: &str, tasks: Option<Vec<Task>>) {
            self.inventory.lock().unwrap().insert(id.into(), tasks);
        }
    }

    #[async_trait]
    impl Source for Fake {
        fn connector_id(&self) -> String {
            "notion".into()
        }

        async fn containers(&self) -> atrium_core::Result<Vec<ContainerRef>> {
            let mut ids: Vec<_> = self.inventory.lock().unwrap().keys().cloned().collect();
            ids.sort();
            Ok(ids.iter().map(|id| container("work", id)).collect())
        }

        async fn changes(
            &self,
            c: &ContainerRef,
            cursor: Option<&Cursor>,
            on_batch: &mut OnBatch<'_>,
        ) -> atrium_core::Result<Cursor> {
            self.calls
                .lock()
                .unwrap()
                .push((c.container_id.clone(), cursor.cloned()));
            let tasks = self.inventory.lock().unwrap()[&c.container_id].clone();
            let Some(tasks) = tasks else {
                return Err(match &self.error {
                    Some(atrium_core::Error::Mapping(m)) => atrium_core::Error::Mapping(m.clone()),
                    _ => atrium_core::Error::connector("notion", "HTTP 502 from Notion"),
                });
            };
            // Incremental passes only see edited pages; the fake has none.
            let tasks = if cursor.is_some() { vec![] } else { tasks };
            // Two batches, to exercise paging.
            let (a, b) = tasks.split_at(tasks.len() / 2);
            for (i, part) in [a, b].into_iter().enumerate() {
                on_batch(TaskChanges {
                    upserted: part.to_vec(),
                    removed: vec![],
                    cursor: format!("2026-11-08T10:0{i}:00.000Z"),
                })?;
            }
            Ok("2026-11-08T10:01:00.000Z".into())
        }

        async fn maps_assignee(&self, c: &ContainerRef) -> atrium_core::Result<bool> {
            Ok(!self.no_assignee.contains(&c.container_id))
        }

        fn reset(&self, c: &ContainerRef) {
            self.resets.lock().unwrap().push(c.container_id.clone());
        }
    }

    fn tasks_of(id: &str, n: usize) -> Vec<Task> {
        let c = container("work", id);
        (0..n)
            .map(|i| task(&c, &format!("{id}-{i}"), &format!("Task {i} of {id}")))
            .collect()
    }

    fn now() -> DateTime<Utc> {
        "2026-11-08T12:00:00Z".parse().unwrap()
    }

    #[tokio::test]
    async fn one_failing_container_does_not_stop_the_others() {
        let cache = cache();
        let src = Fake::default();
        src.set("a", Some(tasks_of("a", 3)));
        src.set("b", None);
        src.set("c", Some(tasks_of("c", 2)));

        let report = pass(&src, &cache, "fp", now()).await;
        assert_eq!(report.failed(), 1);
        assert!(
            report.containers[1]
                .error
                .as_deref()
                .unwrap()
                .contains("502")
        );
        assert_eq!(report.containers[0].upserted, 3);
        assert_eq!(report.containers[2].upserted, 2);
        assert_eq!(cache.query(&TaskFilter::default()).unwrap().len(), 5);

        let status = cache.sync_status().unwrap();
        let b = status
            .iter()
            .find(|s| s.container.container_id == "b")
            .unwrap();
        assert!(b.last_error.as_deref().unwrap().contains("502"));
        assert!(b.last_success_at.is_none());
        let a = status
            .iter()
            .find(|s| s.container.container_id == "a")
            .unwrap();
        assert_eq!(a.last_error, None);
        assert_eq!(a.cursor.as_deref(), Some("2026-11-08T10:01:00.000Z"));
    }

    #[tokio::test]
    async fn incremental_until_a_full_resync_is_due() {
        let cache = cache();
        let src = Fake::default();
        src.set("a", Some(tasks_of("a", 2)));

        assert!(pass(&src, &cache, "fp", now()).await.containers[0].full);
        let r = pass(&src, &cache, "fp", now() + chrono::TimeDelta::minutes(1)).await;
        assert!(!r.containers[0].full);
        // A changed directory forces a full sync.
        let r = pass(&src, &cache, "fp2", now() + chrono::TimeDelta::minutes(2)).await;
        assert!(r.containers[0].full);
        let r = pass(&src, &cache, "fp2", now() + chrono::TimeDelta::minutes(3)).await;
        assert!(!r.containers[0].full);
        let r = pass(
            &src,
            &cache,
            "fp2",
            now() + FULL_RESYNC + chrono::TimeDelta::minutes(2),
        )
        .await;
        assert!(r.containers[0].full);
        let calls = src.calls.lock().unwrap();
        let cursors: Vec<_> = calls.iter().map(|(_, c)| c.is_some()).collect();
        assert_eq!(cursors, [false, true, false, true, false]);
    }

    #[tokio::test]
    async fn full_resync_deletes_vanished_tasks() {
        let cache = cache();
        let src = Fake::default();
        let all = tasks_of("a", 4);
        src.set("a", Some(all.clone()));
        pass(&src, &cache, "fp", now()).await;
        assert_eq!(cache.query(&TaskFilter::default()).unwrap().len(), 4);

        // Two pages were deleted in Notion: an incremental pass cannot tell.
        src.set("a", Some(all[..2].to_vec()));
        pass(&src, &cache, "fp", now() + chrono::TimeDelta::minutes(1)).await;
        assert_eq!(cache.query(&TaskFilter::default()).unwrap().len(), 4);

        let r = pass(&src, &cache, "fp", now() + FULL_RESYNC).await;
        assert!(r.containers[0].full);
        assert_eq!(r.containers[0].removed, 2);
        // The two kept tasks were seen again unchanged; only removals count.
        assert_eq!(r.containers[0].changed, 2);
        assert_eq!(r.changed_events().len(), 1);
        let again = pass(&src, &cache, "fp", now() + FULL_RESYNC * 2).await;
        assert!(again.containers[0].full);
        assert_eq!(again.containers[0].changed, 0);
        assert!(again.changed_events().is_empty());
        let left: Vec<SourceRef> = cache
            .query(&TaskFilter::default())
            .unwrap()
            .into_iter()
            .map(|t| t.source)
            .collect();
        assert_eq!(left, [all[0].source.clone(), all[1].source.clone()]);
    }

    #[tokio::test]
    async fn a_failed_full_sync_deletes_nothing_and_is_retried() {
        let cache = cache();
        let src = Fake::default();
        src.set("a", Some(tasks_of("a", 2)));
        pass(&src, &cache, "fp", now()).await;
        src.set("a", None);
        let r = pass(&src, &cache, "fp", now() + FULL_RESYNC).await;
        assert!(r.containers[0].full && r.containers[0].error.is_some());
        assert_eq!(cache.query(&TaskFilter::default()).unwrap().len(), 2);
        src.set("a", Some(tasks_of("a", 2)));
        let r = pass(&src, &cache, "fp", now() + FULL_RESYNC).await;
        assert!(r.containers[0].full, "still due");
    }

    #[tokio::test]
    async fn unmapped_containers_are_dropped() {
        let cache = cache();
        let src = Fake::default();
        src.set("a", Some(tasks_of("a", 1)));
        src.set("b", Some(tasks_of("b", 1)));
        pass(&src, &cache, "fp", now()).await;
        src.inventory.lock().unwrap().remove("b");
        let r = pass(&src, &cache, "fp", now()).await;
        assert_eq!(r.dropped, [container("work", "b")]);
        assert_eq!(cache.query(&TaskFilter::default()).unwrap().len(), 1);
        assert_eq!(cache.sync_status().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_assignee_field_flag_is_stored_per_container() {
        let cache = cache();
        let src = Fake {
            no_assignee: vec!["personal".into()],
            ..Fake::default()
        };
        src.set("personal", Some(vec![]));
        src.set("team", Some(vec![]));
        pass(&src, &cache, "fp", now()).await;
        let flags: Vec<_> = cache
            .sync_status()
            .unwrap()
            .into_iter()
            .map(|s| (s.container.container_id, s.maps_assignee))
            .collect();
        assert_eq!(
            flags,
            [
                ("personal".into(), Some(false)),
                ("team".into(), Some(true))
            ]
        );
    }

    #[tokio::test]
    async fn mapping_errors_reset_the_container() {
        let cache = cache();
        let src = Fake {
            error: Some(atrium_core::Error::Mapping(
                "Stage: property not found".into(),
            )),
            ..Fake::default()
        };
        src.set("a", None);
        let r = pass(&src, &cache, "fp", now()).await;
        assert!(r.containers[0].error.as_deref().unwrap().contains("Stage"));
        assert_eq!(*src.resets.lock().unwrap(), ["a"]);
    }

    /// The real connector against a mocked Notion.
    mod notion {
        use super::*;
        use crate::notion::{Hub, Write};
        use atrium_core::config::Config;
        use atrium_core::mapping::Mapping;
        use atrium_core::model::TaskDraft;
        use atrium_notion::client::ClientOptions;
        use atrium_notion::{NotionClient, NotionOptions};
        use atrium_store::Db;
        use serde_json::{Value, json};
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const DS: &str = "d5000000-0000-4000-8000-000000000001";
        const BROKEN_DS: &str = "d5000000-0000-4000-8000-000000000002";

        fn page(id: &str, edited: &str) -> Value {
            let mut p: Value = serde_json::from_str(include_str!(
                "../../../connectors/notion/tests/fixtures/page_task.json"
            ))
            .unwrap();
            p["id"] = id.into();
            p["last_edited_time"] = edited.into();
            p
        }

        fn list(results: Value, next: Option<&str>) -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "results": results,
                "next_cursor": next, "has_more": next.is_some()
            }))
        }

        async fn connector() -> (MockServer, NotionConnector) {
            let server = MockServer::start().await;
            let ds: Value = serde_json::from_str(include_str!(
                "../../../connectors/notion/tests/fixtures/data_source_tasks.json"
            ))
            .unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/v1/data_sources/{DS}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(ds))
                .mount(&server)
                .await;
            let client = NotionClient::with_options(
                "t",
                ClientOptions {
                    base_url: server.uri(),
                    min_interval: Duration::ZERO,
                    ..ClientOptions::default()
                },
            );
            let mut c = NotionConnector::new(NotionOptions::default());
            c.add_account("work", client, vec![]);
            let yaml = include_str!("../../../connectors/notion/tests/fixtures/mapping_tasks.yaml");
            c.add_mapping(Mapping::from_yaml(yaml).unwrap()).unwrap();
            c.add_mapping(Mapping::from_yaml(&yaml.replace(DS, BROKEN_DS)).unwrap())
                .unwrap();
            (server, c)
        }

        #[tokio::test]
        async fn a_pass_pages_through_results_and_skips_a_failing_data_source() {
            let (server, c) = connector().await;
            Mock::given(method("GET"))
                .and(path(format!("/v1/data_sources/{BROKEN_DS}")))
                .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                    "object": "error", "status": 404, "code": "object_not_found", "message": "gone"
                })))
                .mount(&server)
                .await;
            let (a, trashed, b) = (
                "c0000000-0000-4000-8000-0000000000a1",
                "c0000000-0000-4000-8000-0000000000a2",
                "c0000000-0000-4000-8000-0000000000a3",
            );
            let mut binned = page(trashed, "2026-11-08T09:01:00.000Z");
            binned["in_trash"] = true.into();
            Mock::given(method("POST"))
                .and(path(format!("/v1/data_sources/{DS}/query")))
                .and(body_partial_json(json!({ "start_cursor": "p2" })))
                .respond_with(list(json!([page(b, "2026-11-08T09:05:00.000Z")]), None))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path(format!("/v1/data_sources/{DS}/query")))
                .respond_with(list(
                    json!([page(a, "2026-11-08T09:00:00.000Z"), binned]),
                    Some("p2"),
                ))
                .mount(&server)
                .await;

            let cache = cache();
            let report = pass(&c, &cache, "fp", now()).await;
            assert_eq!(report.failed(), 1, "{report:?}");
            let ok = report
                .containers
                .iter()
                .find(|r| r.container.container_id == DS)
                .unwrap();
            assert!(ok.full && ok.error.is_none());
            assert_eq!((ok.upserted, ok.removed), (2, 1));

            let ids: Vec<String> = cache
                .query(&TaskFilter::default())
                .unwrap()
                .into_iter()
                .map(|t| t.source.external_id)
                .collect();
            assert_eq!(ids.len(), 2);
            assert!(ids.contains(&a.to_owned()) && ids.contains(&b.to_owned()));
            let state = cache.state(&c.container("work", DS)).unwrap().unwrap();
            assert_eq!(state.cursor.as_deref(), Some("2026-11-08T09:05:00.000Z"));
            assert_eq!(state.maps_assignee, Some(true));
            let broken = cache
                .state(&c.container("work", BROKEN_DS))
                .unwrap()
                .unwrap();
            assert!(broken.last_error.is_some());
        }

        #[tokio::test]
        async fn the_hubs_own_writes_land_in_the_cache() {
            let (server, c) = connector().await;
            let new_page = "c0000000-0000-4000-8000-0000000000b1";
            Mock::given(method("POST"))
                .and(path(format!("/v1/data_sources/{DS}/query")))
                .respond_with(list(json!([]), None))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/pages"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(page(new_page, "2026-11-08T10:00:00.000Z")),
                )
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/v1/pages/{new_page}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(page(new_page, "2026-11-08T10:00:00.000Z")),
                )
                .mount(&server)
                .await;
            let config = Config::from_yaml(
                "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }\n\
                 notion: [{ id: work, token_env: PATH, writable: true }]",
            )
            .unwrap();
            let db = Db::open_in_memory().unwrap();
            crate::migrate(&db).unwrap();
            let cache = Cache::new(db.clone());
            let target = c.container("work", DS);
            let hub = Hub::with_connector(config, c, db)
                .unwrap()
                .with_task_cache(cache.clone());
            let draft = TaskDraft {
                title: "Write quarterly report".into(),
                target: Some(target.clone()),
                status: Some(atrium_core::model::TaskStatus::Todo),
                ..TaskDraft::default()
            };
            hub.queue(
                "work",
                "task.create",
                &Write::Create { draft },
                "k1",
                "test",
            )
            .unwrap();
            let flush = hub.flush("work").await;
            assert!(flush.refused.is_none());

            let source = SourceRef {
                container: target,
                external_id: new_page.into(),
            };
            let cached = cache
                .get(&source)
                .unwrap()
                .expect("cached right after the write");
            assert_eq!(cached.title, "Write quarterly report");
        }
    }
}
