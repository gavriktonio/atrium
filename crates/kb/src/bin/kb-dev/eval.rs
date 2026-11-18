//! `kb-dev eval`: search quality against a file of cases.
//!
//! A case is a query (with optional project and source filters), the
//! documents that should come back, and superseded documents that must rank
//! below them. The report gives recall@k, MRR and the failing cases, and
//! checks each mode against the suite's thresholds.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use atrium_core::context::{KnowledgeBase, SearchQuery};
use atrium_kb::Kb;
use serde_json::Value;

/// How many hits each search fetches; MRR looks this far.
const FETCH: usize = 10;

#[derive(Debug, Clone)]
pub struct Case {
    pub id: String,
    pub kind: String,
    pub query: String,
    pub project: Option<String>,
    pub sources: Vec<String>,
    pub expect: Vec<String>,
    pub below: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gate {
    pub recall: f64,
    pub mrr: f64,
}

#[derive(Debug, Clone)]
pub struct Suite {
    pub k: usize,
    pub cases: Vec<Case>,
    /// Keyed by mode: `keyword` or an embedding space id.
    pub thresholds: BTreeMap<String, Gate>,
}

fn strings(v: &Value, field: &str) -> anyhow::Result<Vec<String>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_string)
                    .with_context(|| format!("{field}: expected strings"))
            })
            .collect(),
        Some(_) => bail!("{field}: expected a list"),
    }
}

fn string(v: &Value, field: &str) -> Option<String> {
    v.get(field).and_then(Value::as_str).map(str::to_string)
}

impl Suite {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parse {}", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let root: Value = serde_json::from_str(text)?;
        let k = root.get("k").and_then(Value::as_u64).unwrap_or(5) as usize;
        if k == 0 {
            bail!("k must be at least 1");
        }
        let mut thresholds = BTreeMap::new();
        if let Some(t) = root.get("thresholds").and_then(Value::as_object) {
            for (mode, g) in t {
                let num = |f: &str| g.get(f).and_then(Value::as_f64).unwrap_or(0.0);
                thresholds.insert(
                    mode.clone(),
                    Gate {
                        recall: num("recall"),
                        mrr: num("mrr"),
                    },
                );
            }
        }
        let mut cases = Vec::new();
        let mut ids = std::collections::BTreeSet::new();
        for (i, c) in root
            .get("cases")
            .and_then(Value::as_array)
            .context("no `cases` list")?
            .iter()
            .enumerate()
        {
            let id = string(c, "id").unwrap_or_else(|| format!("case-{}", i + 1));
            let query = string(c, "query").with_context(|| format!("{id}: no query"))?;
            let expect = strings(c, "expect").with_context(|| id.clone())?;
            if expect.is_empty() {
                bail!("{id}: `expect` is empty");
            }
            if !ids.insert(id.clone()) {
                bail!("duplicate case id {id}");
            }
            cases.push(Case {
                kind: string(c, "kind").unwrap_or_else(|| "other".into()),
                project: string(c, "project"),
                sources: strings(c, "sources").with_context(|| id.clone())?,
                below: strings(c, "below").with_context(|| id.clone())?,
                id,
                query,
                expect,
            });
        }
        Ok(Self {
            k,
            cases,
            thresholds,
        })
    }
}

/// Upserts every Markdown file under `dir`. A file at
/// `<project>/<kind>/<name>.md` gets project `<project>`, source `<kind>`
/// and id `<project>/<kind>/<name>`; files higher up get no project and
/// source `markdown`. Returns the number of documents.
pub async fn ingest_corpus(kb: &Kb, dir: &Path) -> anyhow::Result<usize> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if path.extension().is_some_and(|e| e == "md") {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, &mut files).with_context(|| format!("read corpus {}", dir.display()))?;
    files.sort();
    for path in &files {
        let rel = path.strip_prefix(dir).unwrap_or(path).with_extension("");
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let (project, source) = match parts.as_slice() {
            [p, s, _, ..] => (Some(p.clone()), s.clone()),
            _ => (None, "markdown".to_string()),
        };
        let mut doc = atrium_kb::ingest::markdown_document(dir, path, &source, project.as_ref())?;
        doc.id = parts.join("/");
        doc.url = None;
        kb.upsert(doc).await?;
    }
    Ok(files.len())
}

#[derive(Debug, Clone)]
pub struct CaseResult {
    pub case: Case,
    /// 1-based rank of each expected document, if it came back.
    pub ranks: Vec<Option<usize>>,
    /// Superseded documents that ranked above the best expected one.
    pub misordered: Vec<(String, usize)>,
    pub top: Vec<String>,
}

impl CaseResult {
    fn recall(&self, k: usize) -> f64 {
        let found = self
            .ranks
            .iter()
            .filter(|r| r.is_some_and(|r| r <= k))
            .count();
        found as f64 / self.ranks.len() as f64
    }

    fn best(&self) -> Option<usize> {
        self.ranks.iter().flatten().min().copied()
    }

    pub fn passed(&self, k: usize) -> bool {
        self.recall(k) == 1.0 && self.misordered.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct Report {
    pub mode: String,
    pub k: usize,
    pub recall: f64,
    pub mrr: f64,
    pub results: Vec<CaseResult>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.results.iter().filter(|r| r.passed(self.k)).count()
    }

    pub fn failures(&self) -> impl Iterator<Item = &CaseResult> {
        self.results.iter().filter(|r| !r.passed(self.k))
    }
}

/// Runs every case against `kb`. `mode` labels the report and picks the
/// threshold (`keyword` or the embedding space id).
pub async fn run(kb: &Kb, suite: &Suite, mode: &str) -> anyhow::Result<Report> {
    let mut results = Vec::new();
    for case in &suite.cases {
        let hits = kb
            .search(&SearchQuery {
                text: case.query.clone(),
                limit: FETCH.max(suite.k),
                project: case.project.clone(),
                sources: case.sources.clone(),
                exclude_projects: Vec::new(),
            })
            .await
            .with_context(|| format!("search for case {}", case.id))?;
        let top: Vec<String> = hits.into_iter().map(|h| h.document_id).collect();
        let rank = |id: &str| top.iter().position(|d| d == id).map(|i| i + 1);
        let ranks: Vec<Option<usize>> = case.expect.iter().map(|id| rank(id)).collect();
        let best = ranks.iter().flatten().min().copied();
        let misordered = case
            .below
            .iter()
            .filter_map(|id| {
                let r = rank(id)?;
                best.is_none_or(|b| r < b).then(|| (id.clone(), r))
            })
            .collect();
        results.push(CaseResult {
            case: case.clone(),
            ranks,
            misordered,
            top,
        });
    }
    let n = results.len().max(1) as f64;
    let recall = results.iter().map(|r| r.recall(suite.k)).sum::<f64>() / n;
    let mrr = results
        .iter()
        .map(|r| r.best().map_or(0.0, |b| 1.0 / b as f64))
        .sum::<f64>()
        / n;
    Ok(Report {
        mode: mode.to_string(),
        k: suite.k,
        recall,
        mrr,
        results,
    })
}

/// Prints the summary, a per-kind breakdown and every failing case.
pub fn print(report: &Report, label: &str) {
    println!(
        "{label}: recall@{} {:.3}  MRR {:.3}  passed {}/{}",
        report.k,
        report.recall,
        report.mrr,
        report.passed(),
        report.results.len()
    );
    let mut kinds: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for r in &report.results {
        let e = kinds.entry(r.case.kind.as_str()).or_default();
        e.1 += 1;
        if r.passed(report.k) {
            e.0 += 1;
        }
    }
    let by_kind: Vec<String> = kinds
        .iter()
        .map(|(k, (p, n))| format!("{k} {p}/{n}"))
        .collect();
    println!("  by kind: {}", by_kind.join(", "));
    for r in report.failures() {
        println!("  FAIL {} [{}] {:?}", r.case.id, r.case.kind, r.case.query);
        for (id, rank) in r.case.expect.iter().zip(&r.ranks) {
            match rank {
                Some(n) if *n <= report.k => {}
                Some(n) => println!("       {id}: rank {n}, outside the top {}", report.k),
                None => println!("       {id}: not in the top {}", FETCH.max(report.k)),
            }
        }
        for (id, rank) in &r.misordered {
            println!("       superseded {id} ranks above it (rank {rank})");
        }
        let top: Vec<&str> = r.top.iter().take(3).map(String::as_str).collect();
        println!("       top: {}", top.join(", "));
    }
}

/// Checks a report against `gate`; prints and returns whether it held.
pub fn check(report: &Report, gate: Option<Gate>) -> bool {
    let Some(g) = gate else {
        println!("  gate: none for {}", report.mode);
        return true;
    };
    let ok = report.recall + 1e-9 >= g.recall && report.mrr + 1e-9 >= g.mrr;
    println!(
        "  gate {}: recall {:.3} >= {:.3}, MRR {:.3} >= {:.3}: {}",
        report.mode,
        report.recall,
        g.recall,
        report.mrr,
        g.mrr,
        if ok { "ok" } else { "FAILED" }
    );
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_store::Db;

    fn evals_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("evals")
    }

    #[test]
    fn parses_cases() {
        let s = Suite::parse(
            r#"{"k": 3, "thresholds": {"keyword": {"recall": 0.5, "mrr": 0.4}},
                "cases": [{"id": "a", "query": "q", "expect": ["x"], "below": ["y"],
                           "project": "p", "sources": ["adr"]}]}"#,
        )
        .unwrap();
        assert_eq!(s.k, 3);
        assert_eq!(
            s.thresholds["keyword"],
            Gate {
                recall: 0.5,
                mrr: 0.4
            }
        );
        let c = &s.cases[0];
        assert_eq!((c.project.as_deref(), c.below.len()), (Some("p"), 1));
        assert!(Suite::parse(r#"{"cases": [{"id": "a", "query": "q", "expect": []}]}"#).is_err());
    }

    /// The keyword-only eval on the fixture corpus: every expected document
    /// exists, and the suite meets its own `keyword` threshold.
    #[tokio::test]
    async fn keyword_eval_on_the_fixture_corpus() {
        let suite = Suite::load(&evals_dir().join("cases.json")).unwrap();
        assert!(suite.cases.len() >= 25);
        let kb = Kb::open(Db::open_in_memory().unwrap(), None).unwrap();
        let docs = ingest_corpus(&kb, &evals_dir().join("corpus"))
            .await
            .unwrap();
        assert!(docs >= 20);

        // Every id a case names must be a corpus document.
        let mut known = std::collections::BTreeSet::new();
        for source in ["adr", "plans", "notes"] {
            known.extend(kb.document_ids(source).await.unwrap());
        }
        for c in &suite.cases {
            for id in c.expect.iter().chain(&c.below) {
                assert!(known.contains(id), "case {}: unknown document {id}", c.id);
            }
        }

        let report = run(&kb, &suite, "keyword").await.unwrap();
        print(&report, "keyword only");
        assert!(check(&report, suite.thresholds.get("keyword").copied()));
        // Exact identifiers are what keyword search is for.
        for r in report.results.iter().filter(|r| r.case.kind == "exact") {
            assert!(r.passed(suite.k), "exact case {} failed", r.case.id);
        }
    }
}
