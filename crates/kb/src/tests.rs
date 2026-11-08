use std::sync::Arc;

use chrono::Utc;
use lifehub_ai::embed::MockEmbedder;
use lifehub_core::context::{Document, KnowledgeBase, SearchQuery};
use lifehub_store::Db;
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
