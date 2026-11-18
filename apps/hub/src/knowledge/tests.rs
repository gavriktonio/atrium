use std::sync::{Arc, RwLock};
use std::time::Duration;

use atrium_ai::embed::MockEmbedder;
use atrium_core::config::{Config, KbSource};
use atrium_core::model::{ContainerRef, Project, SourceRef};
use atrium_store::Db;
use chrono::Utc;

use super::crawl::Origin;
use super::fake::{FakeNotion, T0, uid};
use super::state::DocKind;
use super::*;
use crate::registry::Registry;

// Invented workspace: account `personal`.
const WIKI: u64 = 0x100;
const INFRA: u64 = 0x101;
const HOSTING: u64 = 0x102;
const DECISIONS_DB: u64 = 0x200;
const DECISIONS_DS: u64 = 0x201;
const VPS: u64 = 0x210;
const COLO: u64 = 0x211;
const VPS_NOTES: u64 = 0x212;
const ORBIT: u64 = 0x300;
const ORBIT_PLAN: u64 = 0x301;
const TASKS_DB: u64 = 0x400;
const TASKS_DS: u64 = 0x401;
const SOURCES_DB: u64 = 0x500;
const SOURCES_DS: u64 = 0x501;
const HARBOR: u64 = 0x600;

fn id(n: u64) -> String {
    uid(n)
}

fn doc(n: u64) -> String {
    document_id("personal", &uid(n))
}

fn project(pid: &str, account: &str, page: &str) -> Project {
    Project {
        id: pid.into(),
        name: pid[..1].to_uppercase() + &pid[1..],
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

fn registry(projects: Vec<Project>, discovered: &[&str]) -> Registry {
    Registry {
        projects,
        discovered: discovered.iter().map(|s| s.to_string()).collect(),
        refreshed_at: Some(Utc::now()),
        ..Registry::default()
    }
}

fn knowledge() -> Knowledge {
    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let config =
        Config::from_yaml("hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }").unwrap();
    Knowledge::open(db, &config).unwrap()
}

fn config_source(link: &str, name: Option<&str>) -> KbSource {
    KbSource {
        account: Some("personal".into()),
        link: Some(link.into()),
        name: name.map(Into::into),
        purpose: Some("Invented notes".into()),
        ..KbSource::default()
    }
}

/// Wiki > Infra > Hosting, Wiki has the Decisions database (two rows, one
/// with a sub-page); the Orbit project page has a plan sub-page and a task
/// database the registry knows.
fn workspace() -> FakeNotion {
    let n = FakeNotion::new(&["personal", "work"]);
    n.page(
        "personal",
        &id(WIKI),
        "Wiki",
        "# Wiki\n\nThe home of our notes.",
    )
    .sub_page(
        "personal",
        &id(WIKI),
        &id(INFRA),
        "Infra",
        "Servers and the network.",
    )
    .sub_page(
        "personal",
        &id(INFRA),
        &id(HOSTING),
        "Hosting",
        "## Providers\n\nWe compare small providers.\n\n## Costs\n\nAbout twelve a month.",
    )
    .database(
        "personal",
        Some(&id(WIKI)),
        &id(DECISIONS_DB),
        &id(DECISIONS_DS),
        "Decisions",
    )
    .row(
        "personal",
        &id(DECISIONS_DB),
        &id(VPS),
        "Rent a VPS",
        &[
            ("Status", "status", &["Accepted"]),
            ("Tags", "multi_select", &["hosting", "cost"]),
            ("Related", "relation", &[&id(HOSTING)]),
            ("Final", "checkbox", &["Yes"]),
        ],
        "We rent a small machine in Falkenstein.",
    )
    .row(
        "personal",
        &id(DECISIONS_DB),
        &id(COLO),
        "Colocation",
        &[
            ("Status", "status", &["Rejected"]),
            ("Tags", "multi_select", &["hosting"]),
        ],
        "Put our own box in a rack.",
    )
    .sub_page(
        "personal",
        &id(VPS),
        &id(VPS_NOTES),
        "VPS notes",
        "Firewall rules for the machine.",
    )
    .page(
        "personal",
        &id(ORBIT),
        "Orbit",
        "# Orbit\n\nThe launch window opens in March.",
    )
    .sub_page(
        "personal",
        &id(ORBIT),
        &id(ORBIT_PLAN),
        "Plan",
        "Countdown checklist.",
    )
    .database(
        "personal",
        Some(&id(ORBIT)),
        &id(TASKS_DB),
        &id(TASKS_DS),
        "Tasks",
    )
    .row(
        "personal",
        &id(TASKS_DB),
        &uid(0x410),
        "Fuel the rocket",
        &[],
        "Task text.",
    );
    n
}

fn orbit_registry() -> Registry {
    let mut p = project("orbit", "personal", &id(ORBIT));
    p.task_containers.push(ContainerRef {
        connector: "notion".into(),
        account: "personal".into(),
        container_id: id(TASKS_DS),
    });
    registry(vec![p], &["personal", "work"])
}

async fn titles(k: &Knowledge, q: &str, scope: &ReadScope, f: &DocumentQuery) -> Vec<String> {
    let mut t: Vec<String> = k
        .search_documents(q, 10, scope, f)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.title)
        .collect();
    t.sort();
    t
}

fn all() -> ReadScope {
    ReadScope::default()
}

#[tokio::test]
async fn project_pages_are_crawled_with_their_sub_pages_but_not_task_databases() {
    let k = knowledge();
    let n = workspace();
    let reg = orbit_registry();
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!((r.documents, r.rendered, r.unchanged), (2, 2, 0));

    let plan = k
        .get_document(&doc(ORBIT_PLAN), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.summary.path, ["Orbit", "Plan"]);
    assert_eq!(plan.summary.parent_id, Some(doc(ORBIT)));
    assert_eq!(plan.summary.project.as_deref(), Some("orbit"));
    assert_eq!(plan.summary.source_id.as_deref(), Some("project:orbit"));
    assert_eq!(plan.markdown, "Countdown checklist.");
    let orbit = k
        .get_document(&doc(ORBIT), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        orbit.children.len(),
        1,
        "the task database is not knowledge"
    );
    assert_eq!(orbit.children[0].title, "Plan");
    assert!(
        titles(&k, "fuel rocket", &all(), &DocumentQuery::default())
            .await
            .is_empty()
    );

    // Nothing changed: nothing is rendered again.
    let before = n.renders();
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!((r.rendered, r.unchanged, r.deleted), (0, 2, 0));
    assert_eq!(n.renders(), before);

    // An edit is rendered again; the old text is gone.
    n.edit(
        "personal",
        &id(ORBIT_PLAN),
        None,
        "Abort checklist.",
        "2026-11-02T10:00:00Z",
    );
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.rendered, 1);
    assert_eq!(
        titles(&k, "abort", &all(), &DocumentQuery::default()).await,
        ["Plan"]
    );
    assert!(
        titles(&k, "countdown", &all(), &DocumentQuery::default())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn page_sources_take_nested_pages_and_database_rows_with_properties() {
    let k = knowledge().with_sources(vec![config_source(
        &format!(
            "https://www.notion.so/acme/Wiki-{}",
            id(WIKI).replace('-', "")
        ),
        None,
    )]);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.documents, 6, "{r:?}");

    let hosting = k
        .get_document(&doc(HOSTING), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hosting.summary.path, ["Wiki", "Infra", "Hosting"]);
    assert_eq!(hosting.summary.kind.as_deref(), Some("page"));
    assert_eq!(hosting.headings, ["Providers", "Costs"]);

    let vps = k
        .get_document(&doc(VPS), None, &all())
        .await
        .unwrap()
        .unwrap();
    let s = &vps.summary;
    assert_eq!(s.path, ["Wiki", "Decisions", "Rent a VPS"]);
    assert_eq!(s.kind.as_deref(), Some("row"));
    assert_eq!(
        s.parent_id,
        Some(doc(WIKI)),
        "a row's parent is the page with its database"
    );
    assert_eq!(
        s.database
            .as_ref()
            .map(|d| (d.id.as_str(), d.name.as_str())),
        Some((id(DECISIONS_DB).as_str(), "Decisions"))
    );
    assert_eq!(s.properties["Status"], ["Accepted"]);
    assert_eq!(
        s.properties["Related"],
        ["Hosting"],
        "relations show titles"
    );
    assert_eq!(s.properties["Final"], ["Yes"]);
    assert_eq!(vps.children[0].title, "VPS notes");
    let notes = k
        .get_document(&doc(VPS_NOTES), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        notes.summary.path,
        ["Wiki", "Decisions", "Rent a VPS", "VPS notes"]
    );

    // "accepted decisions about hosting": the header and path are searchable.
    let accepted = DocumentQuery {
        properties: vec![("status".into(), "accepted".into())],
        ..DocumentQuery::default()
    };
    let hits = k
        .search_documents("decisions about hosting", 5, &all(), &accepted)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Rent a VPS");
    assert_eq!(hits[0].path, ["Wiki", "Decisions", "Rent a VPS"]);
    assert_eq!(hits[0].source_name.as_deref(), Some("Wiki"));
    let under_infra = DocumentQuery {
        path_prefix: Some("wiki > infra".into()),
        ..DocumentQuery::default()
    };
    assert_eq!(
        titles(&k, "providers servers", &all(), &under_infra).await,
        ["Hosting", "Infra"]
    );

    // One section of a page.
    let costs = k
        .get_document(&doc(HOSTING), Some("costs"), &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(costs.markdown, "## Costs\n\nAbout twelve a month.");
    let err = k
        .get_document(&doc(HOSTING), Some("Nope"), &all())
        .await
        .unwrap_err();
    assert!(format!("{err}").contains("Providers, Costs"), "{err}");

    // By URL and by page id too.
    let url = format!("https://www.notion.so/{}", id(INFRA).replace('-', ""));
    for r in [url.as_str(), id(INFRA).as_str()] {
        let d = k.get_document(r, None, &all()).await.unwrap().unwrap();
        assert_eq!(d.summary.id, doc(INFRA));
    }
}

#[tokio::test]
async fn database_sources_accept_a_data_source_id_and_win_over_the_wider_source() {
    let k = knowledge().with_sources(vec![
        config_source(&id(WIKI), Some("Wiki")),
        config_source(&id(DECISIONS_DS), Some("Decisions log")),
    ]);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    k.crawl(&reg, &n).await.unwrap();

    let sources = k.list_sources(&all()).await.unwrap();
    let names: Vec<(&str, &str, usize)> = sources
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.root_kind.as_deref().unwrap_or("?"),
                s.documents,
            )
        })
        .collect();
    assert_eq!(
        names,
        [("Decisions log", "database", 3), ("Wiki", "page", 3)],
        "rows and their sub-pages belong to the more specific source"
    );
    let vps = k
        .get_document(&doc(VPS), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(vps.summary.path, ["Decisions", "Rent a VPS"]);
    assert_eq!(vps.summary.parent_id, None);
    assert_eq!(vps.summary.source_name.as_deref(), Some("Decisions log"));

    // Listings: by source, top-level only, by parent, paged.
    let decisions = DocumentQuery {
        sources: vec![sources[0].id.clone()],
        ..DocumentQuery::default()
    };
    let l = k.list_documents(&all(), &decisions, 0, 2).await.unwrap();
    let paths: Vec<String> = l.documents.iter().map(|d| d.path.join(" > ")).collect();
    assert_eq!(paths, ["Decisions > Colocation", "Decisions > Rent a VPS"]);
    assert_eq!((l.total, l.next_offset), (3, Some(2)));
    let top = DocumentQuery {
        top_level: true,
        ..decisions.clone()
    };
    assert_eq!(
        k.list_documents(&all(), &top, 0, 10).await.unwrap().total,
        2
    );
    let under_vps = DocumentQuery {
        parent: Some(doc(VPS)),
        ..DocumentQuery::default()
    };
    let l = k.list_documents(&all(), &under_vps, 0, 10).await.unwrap();
    assert_eq!(l.documents[0].title, "VPS notes");
    let rows = DocumentQuery {
        kind: Some(DocKind::Row),
        properties: vec![("Tags".into(), "hosting".into())],
        ..DocumentQuery::default()
    };
    assert_eq!(
        k.list_documents(&all(), &rows, 0, 10).await.unwrap().total,
        2
    );
}

#[tokio::test]
async fn limits_stop_a_source_and_are_reported() {
    let mut k = knowledge().with_sources(vec![config_source(&id(WIKI), None)]);
    k.max = (1, 3);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.limited, 1);
    let s = &k.list_sources(&all()).await.unwrap()[0];
    assert!(s.limit.is_some(), "{s:?}");
    assert!(s.documents <= 3);
    assert!(
        k.get_document(&doc(HOSTING), None, &all())
            .await
            .unwrap()
            .is_none(),
        "two levels down is past the depth limit"
    );
}

#[tokio::test]
async fn unreached_pages_are_removed_and_unreadable_ones_kept() {
    let k = knowledge().with_sources(vec![config_source(&id(WIKI), None)]);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    k.crawl(&reg, &n).await.unwrap();

    // Infra moved out of the wiki; a row was trashed.
    n.unlink("personal", &id(WIKI), &id(INFRA));
    n.edit(
        "personal",
        &id(WIKI),
        None,
        "# Wiki\n\nMoved things.",
        "2026-11-03T10:00:00Z",
    );
    n.trash("personal", &id(COLO));
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.deleted, 3, "{r:?}");
    for gone in [INFRA, HOSTING, COLO] {
        assert!(
            k.get_document(&doc(gone), None, &all())
                .await
                .unwrap()
                .is_none()
        );
    }

    // A row that cannot be read keeps its last version and its sub-page.
    n.failing.lock().unwrap().insert(id(DECISIONS_DS));
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!((r.deleted, r.failed), (0, 1), "{r:?}");
    assert!(
        k.get_document(&doc(VPS_NOTES), None, &all())
            .await
            .unwrap()
            .is_some()
    );

    // A source whose root fails keeps everything.
    n.failing.lock().unwrap().insert(id(WIKI));
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.deleted, 0);
    let s = &k.list_sources(&all()).await.unwrap()[0];
    assert_eq!(s.state, "failed");
    assert!(s.documents > 0);

    // A disabled source takes its documents with it.
    n.failing.lock().unwrap().clear();
    let mut off = config_source(&id(WIKI), None);
    off.enabled = Some(false);
    let k = Knowledge {
        sources: vec![off],
        ..k
    };
    let r = k.crawl(&reg, &n).await.unwrap();
    assert!(r.deleted >= 3, "{r:?}");
    assert_eq!(k.ingest_kb.stats().await.unwrap().documents, 0);
}

#[tokio::test]
async fn project_documents_wait_for_their_accounts_discovery() {
    let k = knowledge();
    let n = workspace();
    n.page(
        "work",
        &id(HARBOR),
        "Harbor",
        "Berth pricing launch is planned for March.",
    );
    let both = registry(
        vec![
            project("orbit", "personal", &id(ORBIT)),
            project("harbor", "work", &id(HARBOR)),
        ],
        &["personal", "work"],
    );
    k.crawl(&both, &n).await.unwrap();
    let harbor = document_id("work", &id(HARBOR));
    assert!(
        k.get_document(&harbor, None, &all())
            .await
            .unwrap()
            .is_some()
    );

    // Work's discovery failed: no projects there, but its documents stay.
    let personal_only = registry(
        vec![project("orbit", "personal", &id(ORBIT))],
        &["personal"],
    );
    let r = k.crawl(&personal_only, &n).await.unwrap();
    assert_eq!(r.deleted, 0);
    // Work answered with no projects at all: they go.
    let answered = registry(
        vec![project("orbit", "personal", &id(ORBIT))],
        &["personal", "work"],
    );
    let r = k.crawl(&answered, &n).await.unwrap();
    assert_eq!(r.deleted, 1);
    assert!(
        k.get_document(&harbor, None, &all())
            .await
            .unwrap()
            .is_none()
    );

    // An account no longer configured loses its documents too.
    k.crawl(&both, &n).await.unwrap();
    let personal = FakeNotion::new(&["personal"]);
    personal.page(
        "personal",
        &id(ORBIT),
        "Orbit",
        "# Orbit\n\nThe launch window opens in March.",
    );
    personal.sub_page(
        "personal",
        &id(ORBIT),
        &id(ORBIT_PLAN),
        "Plan",
        "Countdown checklist.",
    );
    let r = k.crawl(&personal_only, &personal).await.unwrap();
    assert_eq!(r.deleted, 1);
}

#[tokio::test]
async fn reads_honour_accounts_and_archived_projects() {
    let k = knowledge();
    let n = workspace();
    n.page(
        "work",
        &id(HARBOR),
        "Harbor",
        "Berth pricing launch is planned for March.",
    );
    let reg = registry(
        vec![
            project("orbit", "personal", &id(ORBIT)),
            project("harbor", "work", &id(HARBOR)),
        ],
        &["personal", "work"],
    );
    k.crawl(&reg, &n).await.unwrap();
    let any = DocumentQuery::default();
    assert_eq!(
        titles(&k, "launch", &all(), &any).await,
        ["Harbor", "Orbit"]
    );

    let personal = ReadScope {
        accounts: Some(vec!["personal".into()]),
        exclude_projects: vec![],
    };
    assert_eq!(titles(&k, "launch", &personal, &any).await, ["Orbit"]);
    let harbor = document_id("work", &id(HARBOR));
    assert!(
        k.get_document(&harbor, None, &personal)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        k.get_document(&id(HARBOR), None, &personal)
            .await
            .unwrap()
            .is_none(),
        "not by page id either"
    );
    // Orbit, its plan and its task row (the registry here maps no tasks).
    assert_eq!(
        k.list_documents(&personal, &any, 0, 50)
            .await
            .unwrap()
            .total,
        3
    );
    let sources = k.list_sources(&personal).await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "Orbit");

    let nothing = ReadScope {
        accounts: Some(vec![]),
        exclude_projects: vec![],
    };
    assert!(titles(&k, "launch", &nothing, &any).await.is_empty());
    assert!(k.list_sources(&nothing).await.unwrap().is_empty());

    let not_harbor = ReadScope {
        accounts: None,
        exclude_projects: vec!["harbor".into()],
    };
    assert_eq!(titles(&k, "launch", &not_harbor, &any).await, ["Orbit"]);
    assert!(
        k.get_document(&harbor, None, &not_harbor)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(k.list_sources(&not_harbor).await.unwrap().len(), 1);

    // The compatibility search keeps its filters.
    let hits = k
        .search(
            "launch",
            5,
            SearchFilter {
                project: Some("harbor".into()),
                ..SearchFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].account.as_deref(), Some("work"));
    let other = SearchFilter {
        sources: vec!["email".into()],
        ..SearchFilter::default()
    };
    assert!(k.search("launch", 5, other).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_incremental_pass_picks_up_edits_new_pages_and_rows() {
    let k = knowledge().with_sources(vec![config_source(&id(WIKI), None)]);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    k.crawl(&reg, &n).await.unwrap();
    // The cursor is when the crawl started; edits come after it.
    let later = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();

    n.edit(
        "personal",
        &id(HOSTING),
        None,
        "We picked a provider in Helsinki.",
        &later,
    );
    n.sub_page(
        "personal",
        &id(INFRA),
        &uid(0x103),
        "Backups",
        "Nightly snapshots.",
    );
    n.edit("personal", &uid(0x103), None, "Nightly snapshots.", &later);
    n.edit(
        "personal",
        &id(INFRA),
        None,
        "Servers and the network.",
        &later,
    );
    n.row(
        "personal",
        &id(DECISIONS_DB),
        &uid(0x213),
        "Use a CDN",
        &[("Status", "status", &["Proposed"])],
        "Cache the static files.",
    );
    n.edit(
        "personal",
        &uid(0x213),
        None,
        "Cache the static files.",
        &later,
    );
    // Unrelated pages are ignored.
    n.page("personal", &uid(0x999), "Shopping", "Milk and bread.");
    n.edit("personal", &uid(0x999), None, "Milk and bread.", &later);

    let before = n.renders();
    let r = k.incremental(&reg, &n).await.unwrap();
    assert_eq!(n.renders() - before, 4, "{:?}", n.renders.lock().unwrap());
    assert_eq!(r.rendered, 4);
    let any = DocumentQuery::default();
    assert_eq!(titles(&k, "helsinki", &all(), &any).await, ["Hosting"]);
    let backups = k
        .get_document(&uid(0x103), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(backups.summary.path, ["Wiki", "Infra", "Backups"]);
    let cdn = k
        .get_document(&uid(0x213), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cdn.summary.path, ["Wiki", "Decisions", "Use a CDN"]);
    assert_eq!(cdn.summary.properties["Status"], ["Proposed"]);
    assert!(titles(&k, "milk", &all(), &any).await.is_empty());

    // The cursor moved: nothing to do now.
    let before = n.renders();
    k.incremental(&reg, &n).await.unwrap();
    assert_eq!(n.renders(), before);
}

#[tokio::test]
async fn single_pages_are_reindexed_and_refreshed_on_demand() {
    let k = knowledge().with_sources(vec![config_source(&id(WIKI), None)]);
    let n = workspace();
    let reg = registry(vec![], &["personal"]);
    k.crawl(&reg, &n).await.unwrap();

    // A page just written under a known page.
    n.sub_page(
        "personal",
        &id(HOSTING),
        &uid(0x104),
        "DNS",
        "Records live at the registrar.",
    );
    let d = k
        .reindex_with(&reg, &n, "personal", &uid(0x104))
        .await
        .unwrap();
    assert_eq!(d, Some(doc(0x104)));
    let dns = k
        .get_document(&doc(0x104), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dns.summary.path, ["Wiki", "Infra", "Hosting", "DNS"]);
    assert_eq!(dns.summary.parent_id, Some(doc(HOSTING)));
    // A page outside every source.
    n.page("personal", &uid(0x998), "Diary", "Private.");
    assert_eq!(
        k.reindex_with(&reg, &n, "personal", &uid(0x998))
            .await
            .unwrap(),
        None
    );

    // Refreshing a document renders it even when Notion says unchanged.
    let before = n.renders();
    let r = k
        .refresh_with(&reg, &n, RefreshScope::Document(doc(INFRA)))
        .await
        .unwrap();
    assert_eq!(r.documents, 1);
    assert_eq!(n.renders(), before + 1);

    // A refresh through the attached runtime.
    k.attach(Arc::new(workspace()), Arc::new(RwLock::new(reg.clone())));
    let sources = k.list_sources(&all()).await.unwrap();
    let r = k
        .refresh(RefreshScope::Source(sources[0].id.clone()))
        .await
        .unwrap();
    assert_eq!(r.sources, 1);
}

fn sources_db(n: &FakeNotion, account: &str) {
    n.database(
        account,
        None,
        &id(SOURCES_DB),
        &id(SOURCES_DS),
        "Knowledge sources",
    );
    let row = |rid: u64, title: &str, link: &str, enabled: &str, status: &str| {
        let status: Vec<&str> = (!status.is_empty()).then_some(status).into_iter().collect();
        n.row(
            account,
            &id(SOURCES_DB),
            &uid(rid),
            title,
            &[
                ("Link", "url", &[link]),
                ("Enabled", "checkbox", &[enabled]),
                ("Purpose", "rich_text", &["Where decisions go."]),
                ("Project", "select", &["orbit"]),
                ("Atrium", "rich_text", &status),
            ],
            "",
        );
    };
    row(
        0x510,
        "Team wiki",
        &format!("https://app.notion.com/p/{}", id(WIKI).replace('-', "")),
        "Yes",
        "",
    );
    row(
        0x511,
        "Old notes",
        &format!("https://www.notion.so/{}", uid(0x777).replace('-', "")),
        "Yes",
        "",
    );
    row(0x512, "Paused", &id(ORBIT), "No", "");
    row(0x513, "Broken", "", "Yes", "");
}

#[tokio::test]
async fn sources_database_rows_are_sources_and_get_a_status() {
    let db_ref = format!("notion:personal/{}", id(SOURCES_DS));
    let k = knowledge().with_sources(vec![KbSource {
        database: Some(db_ref.clone()),
        ..KbSource::default()
    }]);
    let n = workspace();
    sources_db(&n, "personal");
    n.unshared.lock().unwrap().insert(uid(0x777));
    let reg = registry(
        vec![project("orbit", "personal", &id(ORBIT))],
        &["personal"],
    );
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.statuses, 4, "{r:?}");

    let writes = n.writes.lock().unwrap().clone();
    let status = |rid: u64| {
        writes
            .iter()
            .find(|w| w.1 == uid(rid))
            .map(|w| (w.2.clone(), w.3.clone()))
            .unwrap()
    };
    let (prop, ok) = status(0x510);
    assert_eq!(prop, "Atrium");
    assert!(ok.starts_with("✓ 6 pages indexed · "), "{ok}");
    assert!(status(0x511).1.contains("cannot read"), "{writes:?}");
    assert_eq!(status(0x512).1, "Off: not indexed.");
    assert!(status(0x513).1.starts_with("⚠ Set Link"));

    // The rows' fields reach the documents and the sources listing.
    let wiki = k
        .get_document(&doc(WIKI), None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wiki.summary.project.as_deref(), Some("orbit"));
    assert_eq!(wiki.summary.source_name.as_deref(), Some("Team wiki"));
    let sources = k.list_sources(&all()).await.unwrap();
    let team = sources.iter().find(|s| s.name == "Team wiki").unwrap();
    assert_eq!(
        (team.purpose.as_str(), team.state.as_str(), team.origin),
        ("Where decisions go.", "ok", Origin::Database)
    );
    assert!(team.row_url.is_some());
    let old = sources.iter().find(|s| s.name == "Old notes").unwrap();
    assert_eq!(old.state, "unreadable");
    // The sources database itself is never knowledge.
    assert!(
        k.get_document(&doc(0x510), None, &all())
            .await
            .unwrap()
            .is_none()
    );

    // Every write went through the outbox and the audit log.
    let audited: i64 =
        k.db.conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE connector = 'knowledge:personal'
             AND action = 'knowledge.source_status'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(audited, 4);

    // Unchanged texts are not written again.
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.statuses, 0);

    // A changed row is picked up by the incremental pass.
    let later = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    n.set_property("personal", &uid(0x512), "Enabled", &["Yes"], &later);
    let r = k.incremental(&reg, &n).await.unwrap();
    assert!(r.statuses >= 1, "{r:?}");
    let sources = k.list_sources(&all()).await.unwrap();
    let paused = sources.iter().find(|s| s.name == "Paused").unwrap();
    assert_eq!(paused.state, "ok");
}

#[tokio::test]
async fn read_only_accounts_get_no_status_and_failed_databases_keep_their_sources() {
    let db_ref = format!("notion:personal/{}", id(SOURCES_DS));
    let k = knowledge().with_sources(vec![KbSource {
        database: Some(db_ref),
        ..KbSource::default()
    }]);
    let n = workspace().read_only("personal");
    sources_db(&n, "personal");
    let reg = registry(vec![], &["personal"]);
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.statuses, 0);
    assert!(n.writes.lock().unwrap().is_empty());
    let docs = k.ingest_kb.stats().await.unwrap().documents;
    assert!(docs >= 6);

    // The sources database cannot be read: its sources and documents stay.
    n.failing.lock().unwrap().insert(id(SOURCES_DS));
    let r = k.crawl(&reg, &n).await.unwrap();
    assert_eq!(r.deleted, 0);
    assert_eq!(k.ingest_kb.stats().await.unwrap().documents, docs);
    assert!(
        k.list_sources(&all())
            .await
            .unwrap()
            .iter()
            .any(|s| s.name == "Team wiki")
    );
}

#[test]
fn source_rows_are_read_by_name_and_type() {
    let n = FakeNotion::new(&["personal"]);
    n.database(
        "personal",
        None,
        &id(SOURCES_DB),
        &id(SOURCES_DS),
        "Sources",
    );
    n.row(
        "personal",
        &id(SOURCES_DB),
        &uid(0x520),
        "Recipes",
        &[
            (
                "Where",
                "url",
                &["https://www.notion.so/1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d"],
            ),
            ("Description", "rich_text", &["Cooking"]),
            ("Projects", "relation", &[&id(ORBIT)]),
            ("Sync status", "rich_text", &[]),
        ],
        "",
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let row = rt
        .block_on(n.rows("personal", &id(SOURCES_DS), None))
        .unwrap()
        .remove(0);
    let reg = registry(vec![project("orbit", "personal", &id(ORBIT))], &[]);
    let s = crawl::source_from_row("personal", "notion:personal/x", &row, &reg);
    assert_eq!(
        s.root.as_deref(),
        Some("1a2b3c4d-5e6f-4a1b-8c2d-3e4f5a6b7c8d"),
        "the only URL column"
    );
    assert_eq!(s.purpose, "Cooking");
    assert_eq!(
        s.project.as_deref(),
        Some("orbit"),
        "a relation to the project page"
    );
    assert!(s.enabled, "no checkbox: enabled");
    assert_eq!(s.problem, None);
    assert_eq!(
        s.row.unwrap().status,
        None,
        "no status column found by name"
    );
}

#[tokio::test]
async fn keyword_only_without_an_embedder_and_backfill_later() {
    let k = knowledge();
    assert!(!k.embedder);
    k.crawl(&orbit_registry(), &workspace()).await.unwrap();
    assert!(!k.backfill().await, "nothing waits without an embedder");
    let s = k.stats().await.unwrap();
    assert_eq!((s.documents, s.embedded, s.space), (2, 0, None));

    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let embedder = Arc::new(MockEmbedder::new(64).failing());
    let k = Knowledge::with_embedder(db, Some(embedder.clone()));
    k.crawl(&orbit_registry(), &workspace()).await.unwrap();
    assert_eq!(embedder.calls(), 0, "ingest never waits for the embedder");
    assert!(k.backfill().await, "chunks still wait for vectors");
    assert_eq!(
        titles(&k, "countdown", &all(), &DocumentQuery::default()).await,
        ["Plan"]
    );
    embedder.set_failing(false);
    assert!(!k.backfill().await);
    let s = k.stats().await.unwrap();
    assert_eq!(s.embedded, s.chunks);
}

#[tokio::test]
async fn backups_with_vector_tables_verify() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("atrium.sqlite");
    let db = Db::open(&path).unwrap();
    crate::migrate(&db).unwrap();
    let k = Knowledge::with_embedder(db, Some(Arc::new(MockEmbedder::new(64))));
    k.crawl(&orbit_registry(), &workspace()).await.unwrap();
    assert!(!k.backfill().await);
    drop(k);
    let report = atrium_store::verify(&path).unwrap();
    for m in ["knowledge/0002_sources", "kb/0002_document_meta"] {
        assert!(report.migrations.contains(&m.to_string()), "{m}");
    }
}

#[tokio::test]
async fn reads_pages_through_notion_with_the_markdown_endpoint_or_blocks() {
    use atrium_notion::client::ClientOptions;
    use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let page_a = id(ORBIT);
    let page_b = id(ORBIT_PLAN);
    let fixture = |pid: &str, parent: Value| {
        let mut page: Value = serde_json::from_str(include_str!(
            "../../../../connectors/notion/tests/fixtures/page_task.json"
        ))
        .unwrap();
        page["id"] = pid.into();
        page["parent"] = parent;
        page
    };
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{page_a}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture(
            &page_a,
            json!({ "type": "workspace", "workspace": true }),
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{page_b}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture(
            &page_b,
            json!({ "type": "page_id", "page_id": page_a }),
        )))
        .mount(&server)
        .await;
    // The project page: through the Markdown endpoint, with a child page.
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{page_a}/markdown")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "page_markdown", "id": page_a,
            "markdown": format!("## Scope\n\nInvented quarterly scope notes.\n\n<page url=\"https://www.notion.so/{}\">Plan</page>", page_b.replace('-', "")),
            "truncated": false, "unknown_block_ids": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    // The child: the endpoint is refused, so blocks.
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{page_b}/markdown")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "object": "error", "status": 400, "code": "invalid_request_url", "message": "Invalid request URL."
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/blocks/{page_b}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "results": [
                { "object": "block", "id": "b2", "type": "paragraph", "has_children": false,
                  "paragraph": { "rich_text": [{ "type": "text", "plain_text": "Invented launch checklist." }] } }
            ],
            "next_cursor": null, "has_more": false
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
    let hub = Arc::new(
        crate::notion::Hub::with_connector(config.clone(), connector, db.clone()).unwrap(),
    );
    let k = Knowledge::open(db, &config).unwrap();
    let notion = NotionKnowledge::new(hub);

    let reg = registry(
        vec![project("quarterly", "personal", &page_a)],
        &["personal"],
    );
    let r = k.crawl(&reg, &notion).await.unwrap();
    assert_eq!((r.documents, r.rendered), (2, 2), "{r:?}");
    let r = k.crawl(&reg, &notion).await.unwrap();
    assert_eq!(r.unchanged, 2, "the second pass only reads the pages");

    let hits = k
        .search_documents("quarterly scope", 5, &all(), &DocumentQuery::default())
        .await
        .unwrap();
    assert_eq!(hits[0].title, "Write quarterly report");
    assert_eq!(hits[0].heading, "Scope");
    let child = k
        .get_document(&page_b, None, &all())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.markdown, "Invented launch checklist.\n");
    assert_eq!(
        child.summary.parent_id,
        Some(document_id("personal", &page_a))
    );
}

#[tokio::test(start_paused = true)]
async fn background_job_waits_for_a_registry_refresh_then_crawls_and_polls() {
    let k = Arc::new(knowledge());
    let n = Arc::new(workspace());
    let registry = Arc::new(RwLock::new(Registry {
        refreshed_at: None,
        ..orbit_registry()
    }));
    let job = k.clone().spawn(n.clone(), registry.clone());

    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(n.renders(), 0, "the saved registry may be stale");

    registry.write().unwrap().refreshed_at = Some(Utc::now());
    tokio::time::sleep(REFRESH_POLL + FIRST_INGEST_DELAY + Duration::from_secs(1)).await;
    assert_eq!(n.renders(), 2);

    // An edit after the crawl is picked up by the next incremental pass.
    let later = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    n.edit("personal", &id(ORBIT_PLAN), None, "Moved to April.", &later);
    tokio::time::sleep(INCREMENTAL_EVERY + Duration::from_secs(1)).await;
    assert_eq!(n.renders(), 3);
    job.abort();
}

#[test]
fn account_is_parsed_from_document_ids() {
    assert_eq!(
        account_of(&document_id("work", &uid(1))).as_deref(),
        Some("work")
    );
    assert_eq!(account_of("markdown:notes/a.md"), None);
    let _ = T0;
}
