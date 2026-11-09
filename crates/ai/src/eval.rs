//! Eval harness for `guess_task_properties`: anonymised cases in
//! `crates/ai/evals/` (a shared registry plus one YAML file per case),
//! scored per field. Run with `cargo run -p lifehub-ai --bin ai-eval`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDate;
use chrono_tz::Tz;
use lifehub_core::capture::CapturePayload;
use lifehub_core::model::{Person, Project};
use lifehub_core::{Error, Result};
use serde::Deserialize;

use crate::jobs::guess_task_properties::{
    GuessInput, GuessOutcome, container_key, guess_task_properties,
};
use crate::router::Router;

pub const FIELDS: [&str; 6] = ["title", "project", "target", "assignees", "priority", "due"];

#[derive(Debug, Clone, Deserialize)]
pub struct Registry {
    pub me: String,
    pub timezone: String,
    pub projects: Vec<Project>,
    pub people: Vec<Person>,
}

/// One value, or a list of acceptable values (`[medium, null]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum OneOf<T> {
    One(T),
    Many(Vec<T>),
}

impl<T: PartialEq> OneOf<T> {
    pub fn accepts(&self, v: &T) -> bool {
        match self {
            OneOf::One(x) => x == v,
            OneOf::Many(xs) => xs.contains(v),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    /// Every keyword must appear in the title (case-insensitive);
    /// `a|b` accepts either.
    pub title_keywords: Vec<String>,
    pub project: OneOf<Option<String>>,
    /// Container key, e.g. `notion:work/pix-tasks`.
    pub target: OneOf<Option<String>>,
    /// Exact set, or a list of acceptable sets (`[[sam], []]`).
    pub assignees: OneOf<Vec<String>>,
    pub priority: OneOf<Option<String>>,
    pub due: OneOf<Option<NaiveDate>>,
    /// The deadline wording in the text, when there is one. Documents the
    /// case and feeds the oracle test; not scored.
    #[serde(default)]
    pub due_phrase: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub description: String,
    pub capture: CapturePayload,
    pub expected: Expected,
}

#[derive(Debug, Clone)]
pub struct FieldResult {
    pub field: &'static str,
    pub ok: bool,
    pub got: String,
}

pub struct EvalSet {
    pub registry: Registry,
    pub cases: Vec<Case>,
}

impl EvalSet {
    /// Loads `<dir>/registry.yaml` and `<dir>/cases/*.yaml`, sorted by name.
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |p: &Path| {
            std::fs::read_to_string(p).map_err(|e| Error::Config(format!("{}: {e}", p.display())))
        };
        let registry: Registry = serde_yaml_ng::from_str(&read(&dir.join("registry.yaml"))?)
            .map_err(|e| Error::Config(format!("registry.yaml: {e}")))?;
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir.join("cases"))
            .map_err(|e| Error::Config(format!("cases: {e}")))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
            .collect();
        paths.sort();
        let cases = paths
            .iter()
            .map(|p| {
                serde_yaml_ng::from_str(&read(p)?)
                    .map_err(|e| Error::Config(format!("{}: {e}", p.display())))
            })
            .collect::<Result<_>>()?;
        Ok(Self { registry, cases })
    }

    pub fn timezone(&self) -> Result<Tz> {
        self.registry
            .timezone
            .parse()
            .map_err(|e| Error::Config(format!("timezone: {e}")))
    }

    pub fn input<'a>(&'a self, case: &'a Case) -> Result<GuessInput<'a>> {
        Ok(GuessInput {
            capture: &case.capture,
            projects: &self.registry.projects,
            people: &self.registry.people,
            kb: None,
            me: Some(&self.registry.me),
            timezone: self.timezone()?,
        })
    }
}

fn show<T: std::fmt::Display>(v: &Option<T>) -> String {
    v.as_ref().map_or("null".into(), |x| x.to_string())
}

pub fn score(expected: &Expected, out: &GuessOutcome) -> Vec<FieldResult> {
    let d = &out.draft;
    let title = d.title.to_lowercase();
    let target = d.target.as_ref().map(container_key);
    let priority = d
        .priority
        .map(|p| {
            serde_json::to_value(p)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
        })
        .unwrap_or_default();
    let mut got_people = d.assignees.clone();
    got_people.sort();
    let sorted = |v: &Vec<String>| {
        let mut v = v.clone();
        v.sort();
        v
    };
    let assignees_ok = match &expected.assignees {
        OneOf::One(v) => sorted(v) == got_people,
        OneOf::Many(vs) => vs.iter().any(|v| sorted(v) == got_people),
    };
    vec![
        FieldResult {
            field: "title",
            ok: expected.title_keywords.iter().all(|k| {
                k.split('|')
                    .any(|alt| title.contains(&alt.trim().to_lowercase()))
            }),
            got: d.title.clone(),
        },
        FieldResult {
            field: "project",
            ok: expected.project.accepts(&d.project),
            got: show(&d.project),
        },
        FieldResult {
            field: "target",
            ok: expected.target.accepts(&target),
            got: show(&target),
        },
        FieldResult {
            field: "assignees",
            ok: assignees_ok,
            got: format!("{got_people:?}"),
        },
        FieldResult {
            field: "priority",
            ok: expected.priority.accepts(&priority),
            got: show(&priority),
        },
        FieldResult {
            field: "due",
            ok: expected.due.accepts(&d.due),
            got: show(&d.due),
        },
    ]
}

pub struct CaseRun {
    pub case_id: String,
    pub latency: Duration,
    /// `Err` when the provider failed; otherwise per-field results.
    pub result: std::result::Result<Vec<FieldResult>, String>,
}

/// Runs every case through `router` (normally a single provider).
pub async fn run(set: &EvalSet, router: &Router, filter: Option<&str>) -> Result<Vec<CaseRun>> {
    let mut runs = Vec::new();
    for case in &set.cases {
        if filter.is_some_and(|f| !case.id.contains(f)) {
            continue;
        }
        let input = set.input(case)?;
        let start = std::time::Instant::now();
        let result = guess_task_properties(router, &input)
            .await
            .map(|out| score(&case.expected, &out))
            .map_err(|e| e.to_string());
        runs.push(CaseRun {
            case_id: case.id.clone(),
            latency: start.elapsed(),
            result,
        });
    }
    Ok(runs)
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub cases: usize,
    pub errors: usize,
    /// Correct / scored, per field in [`FIELDS`] order.
    pub field_accuracy: Vec<(&'static str, f32)>,
    pub overall: f32,
    pub mean_latency: Duration,
    pub p50_latency: Duration,
    pub max_latency: Duration,
}

/// Field accuracy counts failed cases as wrong on every field.
pub fn summarise(runs: &[CaseRun]) -> Summary {
    let n = runs.len().max(1) as f32;
    let field_accuracy: Vec<(&'static str, f32)> = FIELDS
        .iter()
        .map(|f| {
            let ok = runs
                .iter()
                .filter(|r| {
                    r.result
                        .as_ref()
                        .is_ok_and(|fs| fs.iter().any(|x| x.field == *f && x.ok))
                })
                .count();
            (*f, ok as f32 / n)
        })
        .collect();
    let overall = field_accuracy.iter().map(|(_, a)| a).sum::<f32>() / FIELDS.len() as f32;
    let mut lat: Vec<Duration> = runs.iter().map(|r| r.latency).collect();
    lat.sort();
    let total: Duration = lat.iter().sum();
    Summary {
        cases: runs.len(),
        errors: runs.iter().filter(|r| r.result.is_err()).count(),
        field_accuracy,
        overall,
        mean_latency: total / runs.len().max(1) as u32,
        p50_latency: lat.get(lat.len() / 2).copied().unwrap_or_default(),
        max_latency: lat.last().copied().unwrap_or_default(),
    }
}

/// The directory with the bundled cases.
pub fn default_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("evals")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::MockProvider;
    use serde_json::{Value, json};
    use std::sync::Arc;

    /// An answer that matches a case's expectations exactly.
    fn oracle(set: &EvalSet, case: &Case) -> Value {
        let first = |o: &OneOf<Option<String>>| match o {
            OneOf::One(v) => v.clone(),
            OneOf::Many(v) => v[0].clone(),
        };
        let due = match &case.expected.due {
            OneOf::One(v) => *v,
            OneOf::Many(v) => v[0],
        };
        let assignees = match &case.expected.assignees {
            OneOf::One(v) => v.clone(),
            OneOf::Many(v) => v[0].clone(),
        };
        let title: Vec<&str> = case
            .expected
            .title_keywords
            .iter()
            .map(|k| k.split('|').next().unwrap_or_default())
            .collect();
        // The model only picks a target for projects with several.
        let several = first(&case.expected.project)
            .and_then(|id| set.registry.projects.iter().find(|p| p.id == id))
            .is_some_and(|p| p.task_containers.len() > 1);
        let target = first(&case.expected.target).filter(|_| several);
        let f = |v: Value| json!({"value": v, "confidence": 0.9, "reason": "", "alternatives": []});
        json!({
            "title": f(json!(title.join(" "))),
            "project": f(json!(first(&case.expected.project))),
            "target": f(json!(target)),
            "assignees": f(json!(assignees)),
            "priority": f(json!(first(&case.expected.priority))),
            "due": {
                "phrase": due.and(case.expected.due_phrase.clone()),
                "confidence": 0.9,
                "reason": ""
            },
            "body": null,
        })
    }

    #[test]
    fn cases_reference_known_ids() {
        let set = EvalSet::load(&default_dir()).unwrap();
        assert!(set.cases.len() >= 10, "{} cases", set.cases.len());
        let projects: Vec<&str> = set
            .registry
            .projects
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        let people: Vec<&str> = set.registry.people.iter().map(|p| p.id.as_str()).collect();
        let targets: Vec<String> = set
            .registry
            .projects
            .iter()
            .flat_map(|p| p.task_containers.iter().map(container_key))
            .collect();
        set.timezone().unwrap();
        for c in &set.cases {
            let all = |o: &OneOf<Option<String>>| match o {
                OneOf::One(v) => vec![v.clone()],
                OneOf::Many(v) => v.clone(),
            };
            for p in all(&c.expected.project).into_iter().flatten() {
                assert!(projects.contains(&p.as_str()), "{}: project {p}", c.id);
            }
            for t in all(&c.expected.target).into_iter().flatten() {
                assert!(targets.contains(&t), "{}: target {t}", c.id);
            }
            let sets = match &c.expected.assignees {
                OneOf::One(v) => vec![v.clone()],
                OneOf::Many(v) => v.clone(),
            };
            let assignable: Vec<&str> = all(&c.expected.project)
                .into_iter()
                .flatten()
                .filter_map(|id| set.registry.projects.iter().find(|p| p.id == id))
                .flat_map(|p| p.people.iter().map(String::as_str))
                .collect();
            for a in sets.iter().flatten() {
                assert!(people.contains(&a.as_str()), "{}: person {a}", c.id);
                assert!(
                    assignable.contains(&a.as_str()),
                    "{}: {a} is not assignable in the expected project",
                    c.id
                );
            }
        }
    }

    #[tokio::test]
    async fn oracle_scores_perfectly() {
        let set = EvalSet::load(&default_dir()).unwrap();
        for case in &set.cases {
            let answer = oracle(&set, case);
            let router = Router::new(vec![Arc::new(MockProvider::fixed("oracle", answer))]);
            let input = set.input(case).unwrap();
            let out = guess_task_properties(&router, &input).await.unwrap();
            for r in score(&case.expected, &out) {
                assert!(r.ok, "{}: {} got {}", case.id, r.field, r.got);
            }
        }
    }

    #[tokio::test]
    async fn failures_count_as_wrong() {
        let set = EvalSet::load(&default_dir()).unwrap();
        let router = Router::new(vec![Arc::new(MockProvider::failing("broken"))]);
        let runs = run(&set, &router, None).await.unwrap();
        let s = summarise(&runs);
        assert_eq!(s.errors, set.cases.len());
        assert_eq!(s.overall, 0.0);
    }
}
