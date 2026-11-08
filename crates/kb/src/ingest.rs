//! Ingestion helpers. Any source can push documents through
//! [`KnowledgeBase::upsert`] / [`KnowledgeBase::delete`]; this module adds a
//! Markdown-folder source (lifehub's own notes, repo docs).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use lifehub_core::context::{Document, KnowledgeBase};
use lifehub_core::model::ProjectId;
use lifehub_core::{Error, Result};
use serde_json::Map;

use crate::Kb;

#[derive(Debug, Default, Clone)]
pub struct IngestReport {
    pub upserted: usize,
    pub deleted: usize,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let hidden = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            walk(&path, out)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// The first `# ` heading, or the file name.
pub fn markdown_title(body: &str, path: &Path) -> String {
    body.lines()
        .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_string()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// A Markdown file as a [`Document`] with id `<source>:<relative path>`.
pub fn markdown_document(
    root: &Path,
    path: &Path,
    source: &str,
    project: Option<&ProjectId>,
) -> Result<Document> {
    let body = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
    let rel = path.strip_prefix(root).unwrap_or(path);
    let updated_at: DateTime<Utc> = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(DateTime::from)
        .unwrap_or_else(|_| Utc::now());
    Ok(Document {
        id: format!("{source}:{}", rel.to_string_lossy().replace('\\', "/")),
        source: source.to_string(),
        title: markdown_title(&body, path),
        body,
        url: std::fs::canonicalize(path)
            .ok()
            .map(|p| format!("file://{}", p.display())),
        project: project.cloned(),
        updated_at,
        metadata: Map::new(),
    })
}

/// Upserts every Markdown file under `dir` and deletes documents of
/// `source` whose files are gone.
pub async fn ingest_markdown_dir(
    kb: &Kb,
    dir: &Path,
    source: &str,
    project: Option<&ProjectId>,
) -> Result<IngestReport> {
    let mut files = Vec::new();
    walk(dir, &mut files).map_err(|e| Error::Config(format!("{}: {e}", dir.display())))?;
    files.sort();
    let mut report = IngestReport::default();
    let mut seen = std::collections::HashSet::new();
    for f in &files {
        let doc = markdown_document(dir, f, source, project)?;
        seen.insert(doc.id.clone());
        kb.upsert(doc).await?;
        report.upserted += 1;
    }
    for id in kb.document_ids(source).await? {
        if !seen.contains(&id) {
            kb.delete(&id).await?;
            report.deleted += 1;
        }
    }
    Ok(report)
}
