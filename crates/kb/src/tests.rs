use std::sync::Arc;

use atrium_ai::embed::MockEmbedder;
use atrium_core::context::{Document, KnowledgeBase, SearchQuery};
use atrium_store::Db;
use chrono::Utc;
use serde_json::Map;

use crate::Kb;

fn doc(id: &str, source: &str, project: Option<&str>, title: &str, body: &str) -> Document {
    Document {
        id: id.into(),
        source: source.into(),
        title: title.into(),
        body: body.into(),
        url: None,
        project: project.map(Into::into),
        updated_at: Utc::now(),
        metadata: Map::new(),
    }
}

fn filter<'a>(
    project: Option<&'a str>,
    sources: &'a [String],
    accounts: Option<&'a [String]>,
) -> crate::VectorFilter<'a> {
    crate::VectorFilter {
        project,
        sources,
        accounts,
        ..Default::default()
    }
}

fn kb() -> (Kb, Arc<MockEmbedder>) {
    let embedder = Arc::new(MockEmbedder::new(64));
    let kb = Kb::open(Db::open_in_memory().unwrap(), Some(embedder.clone())).unwrap();
    (kb, embedder)
}

fn q(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        limit: 5,
        ..Default::default()
    }
}

async fn seed(kb: &Kb) {
    kb.upsert(doc(
        "notion:pix/shadows",
        "notion",
        Some("pixengine"),
        "Shadow rendering",
        "# Shadow rendering\n\nCascaded shadow maps flicker on the Steam Deck.\n\n## Plan\n\nProfile the shadow pass.",
    ))
    .await
    .unwrap();
    kb.upsert(doc(
        "notion:harbor/pricing",
        "notion",
        Some("harbor"),
        "Berth pricing",
        "Seasonal berth pricing goes live in March. Priya owns the pricing sheet.",
    ))
    .await
    .unwrap();
    kb.upsert(doc(
        "email:123",
        "email",
        Some("harbor"),
        "Invoice for October",
        "Please send the updated invoice for October.",
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn hybrid_search_finds_and_filters() {
    let (kb, _) = kb();
    seed(&kb).await;

    let hits = kb.search(&q("shadow flicker")).await.unwrap();
    assert_eq!(hits[0].document_id, "notion:pix/shadows");
    assert_eq!(hits[0].project.as_deref(), Some("pixengine"));
    assert!(hits[0].score > 0.0);

    let mut by_project = q("pricing invoice");
    by_project.project = Some("harbor".into());
    let hits = kb.search(&by_project).await.unwrap();
    assert!(hits.iter().all(|h| h.project.as_deref() == Some("harbor")));
    assert_eq!(hits.len(), 2);

    let mut without = q("pricing invoice");
    without.exclude_projects = vec!["harbor".into()];
    let hits = kb.search(&without).await.unwrap();
    assert!(hits.iter().all(|h| h.project.as_deref() != Some("harbor")));
    without.exclude_projects = vec!["pixengine".into()];
    let hits = kb.search(&without).await.unwrap();
    assert_eq!(hits.len(), 2, "documents of other projects remain");

    let mut by_source = q("pricing invoice October");
    by_source.sources = vec!["email".into()];
    let hits = kb.search(&by_source).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, "email:123");
}

#[tokio::test]
async fn vector_only_match_is_found() {
    let (kb, _) = kb();
    seed(&kb).await;
    // Fuzzy: the mock embedder matches words, FTS needs them too, but RRF
    // must still rank the right document first with one shared word.
    let hits = kb.search(&q("seasonal")).await.unwrap();
    assert_eq!(hits[0].document_id, "notion:harbor/pricing");
}

#[tokio::test]
async fn excluded_projects_take_no_vector_candidates() {
    let (kb, embedder) = kb();
    // More excluded chunks right on the query than there are candidates.
    for i in 0..30 {
        kb.upsert(doc(
            &format!("old/{i}"),
            "notion",
            Some("old"),
            "Berth",
            "berth",
        ))
        .await
        .unwrap();
    }
    // A word the mock embedder puts where "berth" is, which FTS does not
    // match: this document is found by its vector only.
    let near = (0..10_000)
        .map(|n| format!("zq{n}"))
        .find(|w| embedder.vector(w) == embedder.vector("berth"))
        .unwrap();
    kb.upsert(doc(
        "live/1",
        "notion",
        Some("live"),
        &near,
        &format!("{near} shadows"),
    ))
    .await
    .unwrap();
    let mut query = q("berth");
    query.limit = 1;
    query.exclude_projects = vec!["old".into()];
    let hits = kb.search(&query).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, "live/1");
}

#[tokio::test]
async fn reupsert_replaces_chunks_and_only_embeds_changed_text() {
    let (kb, embedder) = kb();
    let body_a = format!(
        "# A\n\n{}\n\n# B\n\n{}",
        "alpha ".repeat(2600),
        "beta ".repeat(2600)
    );
    kb.upsert(doc("d1", "notes", None, "Doc", &body_a))
        .await
        .unwrap();
    let first = embedder.texts_embedded();
    assert!(first >= 2);
    let stats = kb.stats().await.unwrap();
    assert_eq!(stats.chunks, stats.embedded);

    // Same document again: nothing re-chunked or re-embedded.
    kb.upsert(doc("d1", "notes", None, "Doc", &body_a))
        .await
        .unwrap();
    assert_eq!(embedder.texts_embedded(), first);

    // Change only section B: section A's chunks come from the cache.
    let body_b = format!(
        "# A\n\n{}\n\n# B\n\n{}",
        "alpha ".repeat(2600),
        "gamma ".repeat(2600)
    );
    kb.upsert(doc("d1", "notes", None, "Doc", &body_b))
        .await
        .unwrap();
    let changed = embedder.texts_embedded() - first;
    assert!(
        changed > 0 && changed < first,
        "re-embedded {changed} of {first}"
    );

    let stats = kb.stats().await.unwrap();
    assert_eq!(stats.documents, 1);
    assert_eq!(stats.chunks, stats.embedded);
    assert!(kb.search(&q("beta")).await.unwrap().is_empty());
    assert_eq!(kb.search(&q("gamma")).await.unwrap()[0].document_id, "d1");
}

#[tokio::test]
async fn delete_removes_everything() {
    let (kb, _) = kb();
    seed(&kb).await;
    kb.delete("notion:pix/shadows").await.unwrap();
    assert!(kb.search(&q("shadow")).await.unwrap().is_empty());
    let n: i64 = kb
        .db()
        .conn()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM kb_embeddings", [], |r| r.get(0))
        .unwrap();
    let stats = kb.stats().await.unwrap();
    assert_eq!(stats.documents, 2);
    assert_eq!(n as usize, stats.chunks);
}

#[tokio::test]
async fn embedder_down_keeps_keyword_search_and_backfills() {
    let (kb, embedder) = kb();
    embedder.set_failing(true);
    seed(&kb).await;
    let stats = kb.stats().await.unwrap();
    assert_eq!(stats.embedded, 0);
    assert_eq!(
        kb.search(&q("invoice")).await.unwrap()[0].document_id,
        "email:123"
    );

    embedder.set_failing(false);
    let n = kb.backfill_embeddings().await.unwrap();
    assert_eq!(n, stats.chunks);
    assert_eq!(kb.stats().await.unwrap().embedded, stats.chunks);
}

#[tokio::test]
async fn new_space_gets_its_own_table_and_backfills() {
    let db = Db::open_in_memory().unwrap();
    let kb1 = Kb::open(db.clone(), Some(Arc::new(MockEmbedder::new(32)))).unwrap();
    seed(&kb1).await;
    let kb2 = Kb::open(db, Some(Arc::new(MockEmbedder::new(48)))).unwrap();
    assert_eq!(kb2.stats().await.unwrap().embedded, 0);
    kb2.backfill_embeddings().await.unwrap();
    let s = kb2.stats().await.unwrap();
    assert_eq!(s.embedded, s.chunks);
    assert_eq!(s.space.as_deref(), Some("mock@48"));
}

#[tokio::test]
async fn keyword_only_without_embedder() {
    let kb = Kb::open(Db::open_in_memory().unwrap(), None).unwrap();
    seed(&kb).await;
    assert_eq!(
        kb.search(&q("berth")).await.unwrap()[0].document_id,
        "notion:harbor/pricing"
    );
}

#[tokio::test]
async fn ingests_a_markdown_folder() {
    let (kb, _) = kb();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(
        dir.path().join("a.md"),
        "# Alpha note\n\nsomething about rehearsals",
    )
    .unwrap();
    std::fs::write(dir.path().join("sub/b.md"), "no heading, mentions invoices").unwrap();
    std::fs::write(dir.path().join("skip.txt"), "not markdown").unwrap();
    let r = crate::ingest::ingest_markdown_dir(&kb, dir.path(), "notes", None)
        .await
        .unwrap();
    assert_eq!(r.upserted, 2);
    let hits = kb.search(&q("rehearsals")).await.unwrap();
    assert_eq!(hits[0].title, "Alpha note");
    assert_eq!(
        kb.document_ids("notes").await.unwrap(),
        vec!["notes:a.md", "notes:sub/b.md"]
    );

    std::fs::remove_file(dir.path().join("a.md")).unwrap();
    let r = crate::ingest::ingest_markdown_dir(&kb, dir.path(), "notes", None)
        .await
        .unwrap();
    assert_eq!(r.deleted, 1);
}

/// Blocks `embed` calls whose texts contain `word` until released.
struct GatedEmbedder {
    inner: MockEmbedder,
    word: String,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Semaphore,
}

impl GatedEmbedder {
    fn new(word: &str) -> Self {
        Self {
            inner: MockEmbedder::new(64),
            word: word.into(),
            entered: tokio::sync::Notify::new(),
            gate: tokio::sync::Semaphore::new(0),
        }
    }
}

#[async_trait::async_trait]
impl atrium_ai::Embedder for GatedEmbedder {
    fn space(&self) -> &str {
        self.inner.space()
    }
    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
    async fn embed(&self, texts: &[String]) -> atrium_core::Result<Vec<Vec<f32>>> {
        if texts.iter().any(|t| t.contains(&self.word)) {
            self.entered.notify_one();
            self.gate.acquire().await.unwrap().forget();
        }
        self.inner.embed(texts).await
    }
}

/// The stored vector of the document's only chunk, and the chunk's id.
fn stored_vector(kb: &Kb, doc_id: &str) -> (i64, Option<Vec<u8>>) {
    let conn = kb.db().conn().unwrap();
    let chunk_id: i64 = conn
        .query_row(
            "SELECT id FROM kb_chunks WHERE document_id = ?1",
            [doc_id],
            |r| r.get(0),
        )
        .unwrap();
    let v = conn
        .query_row(
            "SELECT embedding FROM kb_vec_1 WHERE chunk_id = ?1",
            [chunk_id],
            |r| r.get(0),
        )
        .ok();
    (chunk_id, v)
}

fn expected_vector(e: &MockEmbedder, title: &str, body: &str) -> Vec<u8> {
    crate::vector_bytes(&e.vector(&crate::embed_text(title, "", body)))
}

#[tokio::test]
async fn slow_embedding_of_replaced_text_is_discarded() {
    let embedder = Arc::new(GatedEmbedder::new("alpha"));
    let kb = Kb::open(Db::open_in_memory().unwrap(), Some(embedder.clone())).unwrap();

    // Upsert v1 and stall inside the embedder.
    let first = {
        let kb = kb.clone();
        tokio::spawn(async move {
            kb.upsert(doc("d1", "notes", None, "Doc", "alpha text"))
                .await
        })
    };
    embedder.entered.notified().await;
    let (old_id, _) = stored_vector(&kb, "d1");

    // Replace it with v2 while v1's embedding is in flight; v2 reuses the id.
    kb.upsert(doc("d1", "notes", None, "Doc", "beta text"))
        .await
        .unwrap();
    let (new_id, v) = stored_vector(&kb, "d1");
    assert_eq!(old_id, new_id, "the test relies on chunk id reuse");
    let want = expected_vector(&embedder.inner, "Doc", "beta text");
    assert_eq!(v.as_deref(), Some(want.as_slice()));

    // v1's embedding finishes late and must not overwrite v2's vector.
    embedder.gate.add_permits(1);
    first.await.unwrap().unwrap();
    let (_, v) = stored_vector(&kb, "d1");
    assert_eq!(v.as_deref(), Some(want.as_slice()));
    let cached: i64 = kb
        .db()
        .conn()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM kb_embeddings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cached, 1, "the stale vector is not cached");
}

#[tokio::test]
async fn backfill_racing_an_upsert_keeps_the_new_vector() {
    let embedder = Arc::new(GatedEmbedder::new("alpha"));
    let db = Db::open_in_memory().unwrap();
    // Store v1 without vectors (keyword-only), then backfill with the gated embedder.
    Kb::open(db.clone(), None)
        .unwrap()
        .upsert(doc("d1", "notes", None, "Doc", "alpha text"))
        .await
        .unwrap();
    let kb = Kb::open(db, Some(embedder.clone())).unwrap();
    let backfill = {
        let kb = kb.clone();
        tokio::spawn(async move { kb.backfill_embeddings().await })
    };
    embedder.entered.notified().await;

    kb.upsert(doc("d1", "notes", None, "Doc", "beta text"))
        .await
        .unwrap();
    embedder.gate.add_permits(1);
    assert_eq!(
        backfill.await.unwrap().unwrap(),
        0,
        "nothing stale is stored"
    );

    let (_, v) = stored_vector(&kb, "d1");
    let want = expected_vector(&embedder.inner, "Doc", "beta text");
    assert_eq!(v.as_deref(), Some(want.as_slice()));
}

#[tokio::test]
async fn excluded_sources_cannot_crowd_out_vector_results() {
    let (kb, embedder) = kb();
    // 40 chat messages match the query best, more than the KNN candidate pool.
    for i in 0..40 {
        kb.upsert(doc(
            &format!("chat:{i}"),
            "chat",
            None,
            "Standup",
            "shader cache rollout plan",
        ))
        .await
        .unwrap();
    }
    kb.upsert(doc(
        "email:1",
        "email",
        None,
        "Re: rollout",
        "shader cache rollout notes from finance",
    ))
    .await
    .unwrap();
    kb.upsert(doc(
        "notion:1",
        "notion",
        Some("pix"),
        "Rollout",
        "shader cache rollout timeline and owners",
    ))
    .await
    .unwrap();

    let sources = vec!["email".to_string(), "notion".to_string()];
    {
        let query = crate::vector_bytes(&embedder.vector("shader cache rollout plan"));
        let table = "kb_vec_1";
        let conn = kb.db().conn().unwrap();
        let ids =
            crate::vector_ranked(&conn, table, &query, filter(None, &sources, None), 20).unwrap();
        let docs: Vec<String> = ids
            .iter()
            .map(|id| {
                conn.query_row(
                    "SELECT document_id FROM kb_chunks WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .collect();
        assert_eq!(docs.len(), 2, "{docs:?}");
        assert!(docs.contains(&"email:1".to_string()) && docs.contains(&"notion:1".to_string()));

        // Project and source filters together.
        let ids = crate::vector_ranked(
            &conn,
            table,
            &query,
            filter(Some("pix"), &sources, None),
            20,
        )
        .unwrap();
        assert_eq!(ids.len(), 1);

        // A repeated source filter must not fill the pool with duplicates.
        let repeated: Vec<String> = std::iter::repeat_n("email".to_string(), 25)
            .chain(["notion".to_string()])
            .collect();
        let once =
            crate::vector_ranked(&conn, table, &query, filter(None, &sources, None), 20).unwrap();
        let many =
            crate::vector_ranked(&conn, table, &query, filter(None, &repeated, None), 20).unwrap();
        assert_eq!(many, once);
    }

    // Through the public search too.
    let mut q = q("shader cache rollout plan");
    q.sources = sources;
    let hits = kb.search(&q).await.unwrap();
    assert_eq!(hits.len(), 2);

    // Repeating a source filter changes nothing: no duplicate candidates
    // eating the pool, and no extra fusion weight.
    let mut repeated = q.clone();
    repeated.sources = std::iter::repeat_n("email".to_string(), 25)
        .chain(["notion".to_string()])
        .collect();
    let again = kb.search(&repeated).await.unwrap();
    let ids = |h: &[atrium_core::context::SearchHit]| {
        h.iter().map(|h| h.document_id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(ids(&again), ids(&hits));
}

#[tokio::test]
async fn scoped_search_filters_by_account_and_returns_the_chunk() {
    let (kb, _) = kb();
    let with_account = |id: &str, account: Option<&str>| {
        let mut d = doc(
            id,
            "notion-project-pages",
            Some("orbit"),
            "Launch window",
            "## Weather\n\nThe launch window opens when the crosswind drops.",
        );
        if let Some(a) = account {
            d.metadata.insert("account".into(), a.into());
        }
        d
    };
    kb.upsert(with_account("p:personal", Some("personal")))
        .await
        .unwrap();
    kb.upsert(with_account("p:work", Some("work")))
        .await
        .unwrap();
    kb.upsert(with_account("p:none", None)).await.unwrap();

    let ids = |hits: Vec<crate::ScopedHit>| {
        let mut ids: Vec<String> = hits.into_iter().map(|h| h.hit.document_id).collect();
        ids.sort();
        ids
    };
    let all = kb
        .search_scoped(&q("crosswind launch"), None)
        .await
        .unwrap();
    assert_eq!(ids(all.clone()), ["p:none", "p:personal", "p:work"]);
    let personal = all
        .iter()
        .find(|h| h.hit.document_id == "p:personal")
        .unwrap();
    assert_eq!(personal.source, "notion-project-pages");
    assert_eq!(personal.account.as_deref(), Some("personal"));
    assert_eq!(personal.heading, "Weather");
    assert!(personal.text.contains("crosswind drops"));

    let work = vec!["work".to_string()];
    let hits = kb
        .search_scoped(&q("crosswind launch"), Some(&work))
        .await
        .unwrap();
    assert_eq!(ids(hits), ["p:work"]);
    let none: Vec<String> = Vec::new();
    let hits = kb
        .search_scoped(&q("crosswind launch"), Some(&none))
        .await
        .unwrap();
    assert!(hits.is_empty());
}

#[tokio::test]
async fn other_accounts_cannot_crowd_out_vector_results() {
    let (kb, embedder) = kb();
    let with_account = |id: String, account: &str, body: &str| {
        let mut d = doc(&id, "notion-project-pages", None, "Notes", body);
        d.metadata.insert("account".into(), account.into());
        d
    };
    // 40 work pages match the query best, more than the KNN candidate pool.
    for i in 0..40 {
        kb.upsert(with_account(
            format!("work:{i}"),
            "work",
            "quarterly roadmap review",
        ))
        .await
        .unwrap();
    }
    kb.upsert(with_account(
        "personal:1".into(),
        "personal",
        "quarterly roadmap for the garden",
    ))
    .await
    .unwrap();

    let query = crate::vector_bytes(&embedder.vector("quarterly roadmap review"));
    let conn = kb.db().conn().unwrap();
    let personal = vec!["personal".to_string()];
    let ids = crate::vector_ranked(
        &conn,
        "kb_vec_1",
        &query,
        filter(None, &[], Some(&personal)),
        20,
    )
    .unwrap();
    let docs: Vec<String> = ids
        .iter()
        .map(|id| {
            conn.query_row(
                "SELECT document_id FROM kb_chunks WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(docs, ["personal:1"]);
    // Unfiltered, the work pages fill the pool.
    let all = crate::vector_ranked(&conn, "kb_vec_1", &query, filter(None, &[], None), 20).unwrap();
    assert_eq!(all.len(), 20);
    assert!(!all.contains(&ids[0]));
    let none: Vec<String> = Vec::new();
    assert!(
        crate::vector_ranked(
            &conn,
            "kb_vec_1",
            &query,
            filter(None, &[], Some(&none)),
            20
        )
        .unwrap()
        .is_empty()
    );
}

fn structured(
    id: &str,
    title: &str,
    body: &str,
    source_id: &str,
    path: &[&str],
    props: &[(&str, &[&str])],
) -> Document {
    let mut d = doc(id, "notion", None, title, body);
    let meta = crate::DocMeta {
        account: Some("personal".into()),
        page_id: Some(id.rsplit(':').next().unwrap().into()),
        source_id: Some(source_id.into()),
        source_name: Some(path[0].into()),
        kind: Some(if props.is_empty() { "page" } else { "row" }.into()),
        parent_id: None,
        path: path.iter().map(|s| s.to_string()).collect(),
        database_id: None,
        database_name: None,
        properties: props
            .iter()
            .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
            .collect(),
    };
    meta.write_to(&mut d.metadata);
    d
}

async fn seed_structured(kb: &Kb) {
    for d in [
        structured(
            "notion:personal:wiki",
            "Wiki",
            "# Wiki\n\nThe home of the notes.",
            "src-wiki",
            &["Wiki"],
            &[],
        ),
        structured(
            "notion:personal:infra",
            "Infra",
            "Servers and the network.",
            "src-wiki",
            &["Wiki", "Infra"],
            &[],
        ),
        structured(
            "notion:personal:vps",
            "Rent a VPS",
            "We rent a small machine in Falkenstein.",
            "src-decisions",
            &["Decisions", "Rent a VPS"],
            &[("Status", &["Accepted"]), ("Tags", &["hosting", "cost"])],
        ),
        structured(
            "notion:personal:colo",
            "Colocation",
            "Put our own box in a rack.",
            "src-decisions",
            &["Decisions", "Colocation"],
            &[("Status", &["Rejected"]), ("Tags", &["hosting"])],
        ),
    ] {
        kb.upsert(d).await.unwrap();
    }
}

#[tokio::test]
async fn structured_documents_filter_by_source_path_and_properties() {
    let (kb, _) = kb();
    seed_structured(&kb).await;
    let ids = |hits: Vec<crate::ScopedHit>| -> Vec<String> {
        let mut v: Vec<String> = hits.into_iter().map(|h| h.hit.document_id).collect();
        v.sort();
        v
    };

    // The property header is keyword-searchable although not in the body.
    let accepted = crate::DocFilter {
        properties: vec![("status".into(), "accepted".into())],
        ..Default::default()
    };
    let hits = kb.search_filtered("hosting", 5, &accepted).await.unwrap();
    assert_eq!(ids(hits.clone()), ["notion:personal:vps"]);
    assert_eq!(hits[0].meta.path, ["Decisions", "Rent a VPS"]);
    assert_eq!(hits[0].meta.properties["Tags"], ["hosting", "cost"]);
    let hosting = crate::DocFilter {
        properties: vec![("Tags".into(), "Hosting".into())],
        ..Default::default()
    };
    assert_eq!(
        ids(kb
            .search_filtered("rack machine", 5, &hosting)
            .await
            .unwrap()),
        ["notion:personal:colo", "notion:personal:vps"]
    );

    let infra = crate::DocFilter {
        path_prefix: crate::meta::parse_path("wiki > INFRA"),
        ..Default::default()
    };
    assert_eq!(
        ids(kb
            .search_filtered("servers network notes", 5, &infra)
            .await
            .unwrap()),
        ["notion:personal:infra"]
    );
    // Whole segments only: `Wik` is no prefix of `Wiki`.
    let partial = crate::DocFilter {
        path_prefix: vec!["Wik".into()],
        ..Default::default()
    };
    assert!(
        kb.search_filtered("notes", 5, &partial)
            .await
            .unwrap()
            .is_empty()
    );

    let wiki = crate::DocFilter {
        source_ids: vec!["src-wiki".into()],
        ..Default::default()
    };
    let listed = kb.list_documents(&wiki, 0, 10).await.unwrap();
    assert_eq!(listed.total, 2);
    let titles: Vec<&str> = listed.documents.iter().map(|d| d.title.as_str()).collect();
    assert_eq!(titles, ["Wiki", "Infra"], "a parent sorts before its child");
    assert!(listed.documents[0].body.is_none());
    let page = kb
        .list_documents(&crate::DocFilter::default(), 1, 2)
        .await
        .unwrap();
    assert_eq!((page.total, page.documents.len()), (4, 2));

    let counts = kb.counts_by_source().await.unwrap();
    assert_eq!((counts["src-wiki"], counts["src-decisions"]), (2, 2));
}

#[tokio::test]
async fn documents_are_read_back_whole_and_removed_with_their_structure() {
    let (kb, _) = kb();
    seed_structured(&kb).await;
    let d = kb
        .get_document("notion:personal:vps")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        d.body.as_deref(),
        Some("We rent a small machine in Falkenstein.")
    );
    assert_eq!(d.meta.source_id.as_deref(), Some("src-decisions"));
    assert_eq!(
        kb.documents_for_page("vps").await.unwrap(),
        ["notion:personal:vps"]
    );

    kb.delete("notion:personal:vps").await.unwrap();
    assert!(
        kb.get_document("notion:personal:vps")
            .await
            .unwrap()
            .is_none()
    );
    let conn = kb.db().conn().unwrap();
    let left: i64 = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM kb_document_meta WHERE document_id = 'notion:personal:vps')
                  + (SELECT COUNT(*) FROM kb_properties WHERE document_id = 'notion:personal:vps')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_changed_property_reembeds_the_document() {
    let (kb, embedder) = kb();
    seed_structured(&kb).await;
    let before = embedder.calls();
    seed_structured(&kb).await;
    assert_eq!(
        embedder.calls(),
        before,
        "unchanged documents are not embedded again"
    );
    kb.upsert(structured(
        "notion:personal:colo",
        "Colocation",
        "Put our own box in a rack.",
        "src-decisions",
        &["Decisions", "Colocation"],
        &[("Status", &["Accepted"])],
    ))
    .await
    .unwrap();
    assert!(embedder.calls() > before);
    let accepted = crate::DocFilter {
        properties: vec![("Status".into(), "Accepted".into())],
        ..Default::default()
    };
    assert_eq!(kb.list_documents(&accepted, 0, 10).await.unwrap().total, 2);
}

#[test]
fn sections_are_cut_at_the_next_heading_of_their_level() {
    let body = "# Plan\n\nIntro.\n\n## Risks\n\nFlood.\n\n```\n# not a heading\n```\n\n### Detail\n\nDeep.\n\n## Budget\n\nSmall.\n";
    assert_eq!(
        crate::meta::section(body, "risks").unwrap(),
        "## Risks\n\nFlood.\n\n```\n# not a heading\n```\n\n### Detail\n\nDeep."
    );
    assert_eq!(
        crate::meta::section(body, "Plan > Budget").unwrap(),
        "## Budget\n\nSmall."
    );
    assert!(crate::meta::section(body, "Nope").is_none());
    assert_eq!(crate::meta::value_key("TRUE"), "yes");
}
