//! Task dependencies (ADR 0028): the tasks a task is blocked by and
//! blocking, and whether it is blocked, from the task cache.
//!
//! A blocker is in the task's own database (Notion's dependencies are a
//! self-relation), so every link is an `external_id` in the task's own
//! container. A blocker the cache does not have (not synced yet, or gone)
//! is listed by ref but does not block.
//!
//! `blocked` is worked out here and never written: the task's status is
//! what someone set by hand.

use std::collections::{HashMap, HashSet};

use atrium_core::api::{TaskLink, task_ref};
use atrium_core::model::{SourceRef, Task, TaskStatus};

use crate::tasks::{Cache, MAX_DEPTH};

/// What a task says about the tasks it waits for and holds up.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dependencies {
    pub blocked_by: Vec<TaskLink>,
    pub blocking: Vec<TaskLink>,
    /// A task it is blocked by is still open.
    pub blocked: bool,
}

fn at(near: &SourceRef, id: &str) -> SourceRef {
    SourceRef {
        container: near.container.clone(),
        external_id: id.to_owned(),
    }
}

fn closed(t: &Task) -> bool {
    matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// The dependencies of each of `tasks`, in order.
pub fn of(cache: &Cache, tasks: &[&Task]) -> anyhow::Result<Vec<Dependencies>> {
    if tasks
        .iter()
        .all(|t| t.blocked_by.is_empty() && t.blocking.is_empty())
    {
        return Ok(vec![Dependencies::default(); tasks.len()]);
    }
    let linked: Vec<SourceRef> = tasks
        .iter()
        .flat_map(|t| {
            t.blocked_by
                .iter()
                .chain(&t.blocking)
                .map(|id| at(&t.source, id))
        })
        .collect();
    let mut known: HashMap<SourceRef, Task> = tasks
        .iter()
        .map(|t| (t.source.clone(), (*t).clone()))
        .collect();
    let missing: Vec<&SourceRef> = linked.iter().filter(|s| !known.contains_key(s)).collect();
    known.extend(cache.get_many(missing)?);
    let keys = cache.keys_of(&linked)?;
    let link = |s: &SourceRef| {
        let t = known.get(s);
        TaskLink {
            task_ref: task_ref(s),
            key: keys.get(s).cloned(),
            title: t.map(|t| t.title.clone()).unwrap_or_default(),
            status: t.and_then(|t| t.status.clone()),
            size: t.and_then(|t| t.size),
            due: t.and_then(|t| t.due),
            progress: None,
        }
    };
    Ok(tasks
        .iter()
        .map(|t| {
            let blockers: Vec<SourceRef> =
                t.blocked_by.iter().map(|id| at(&t.source, id)).collect();
            Dependencies {
                blocked: blockers
                    .iter()
                    .any(|s| known.get(s).is_some_and(|b| !closed(b))),
                blocked_by: blockers.iter().map(link).collect(),
                blocking: t
                    .blocking
                    .iter()
                    .map(|id| link(&at(&t.source, id)))
                    .collect(),
            }
        })
        .collect())
}

/// For each of `tasks` blocked by a task the cache has: whether one of
/// those is still open. Tasks without known blockers are left out.
pub fn waiting(cache: &Cache, tasks: &[Task]) -> anyhow::Result<HashMap<SourceRef, bool>> {
    let mut known: HashMap<SourceRef, Task> = tasks
        .iter()
        .map(|t| (t.source.clone(), t.clone()))
        .collect();
    let blockers: Vec<SourceRef> = tasks
        .iter()
        .flat_map(|t| t.blocked_by.iter().map(|id| at(&t.source, id)))
        .filter(|s| !known.contains_key(s))
        .collect();
    known.extend(cache.get_many(&blockers)?);
    let mut out = HashMap::new();
    for t in tasks {
        let found: Vec<&Task> = t
            .blocked_by
            .iter()
            .filter_map(|id| known.get(&at(&t.source, id)))
            .collect();
        if !found.is_empty() {
            out.insert(t.source.clone(), found.iter().any(|b| !closed(b)));
        }
    }
    Ok(out)
}

/// Whether `task` blocked by `blocker` would close a loop: `blocker` is
/// `task`, or waits for it through the tasks it is blocked by.
pub fn would_loop(cache: &Cache, task: &SourceRef, blocker: &SourceRef) -> anyhow::Result<bool> {
    let mut seen: HashSet<SourceRef> = HashSet::new();
    let mut level = vec![blocker.clone()];
    for _ in 0..=MAX_DEPTH {
        level.retain(|s| seen.insert(s.clone()));
        if level.contains(task) {
            return Ok(true);
        }
        let below: Vec<SourceRef> = cache
            .get_many(&level)?
            .into_values()
            .flat_map(|t| {
                t.blocked_by
                    .iter()
                    .map(|id| at(&t.source, id))
                    .collect::<Vec<_>>()
            })
            .filter(|s| !seen.contains(s))
            .collect();
        if below.is_empty() {
            break;
        }
        level = below;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::tests::{cache, container, task};

    fn dep(blocked_by: &[&str], blocking: &[&str], status: TaskStatus, mut t: Task) -> Task {
        t.blocked_by = blocked_by.iter().map(|k| (*k).to_owned()).collect();
        t.blocking = blocking.iter().map(|k| (*k).to_owned()).collect();
        t.status = Some(status);
        t
    }

    #[test]
    fn a_task_is_blocked_while_a_blocker_is_open() {
        let c = cache();
        let db = container("personal", "d1");
        use TaskStatus::*;
        // license waits for build (open) and account (done); gone is not cached.
        for t in [
            dep(
                &["build", "account", "gone"],
                &[],
                Todo,
                task(&db, "license", "Get a license"),
            ),
            dep(&[], &["license"], InProgress, task(&db, "build", "Build")),
            dep(&[], &["license"], Done, task(&db, "account", "Account")),
        ] {
            c.upsert(&t).unwrap();
        }
        let get = |id: &str| c.get(&task(&db, id, "").source).unwrap().unwrap();
        let license = get("license");
        let d = of(&c, &[&license]).unwrap().remove(0);
        assert!(d.blocked);
        assert_eq!(
            d.blocked_by
                .iter()
                .map(|l| l.title.as_str())
                .collect::<Vec<_>>(),
            ["Build", "Account", ""]
        );
        assert_eq!(d.blocked_by[0].status, Some(InProgress));
        let build = get("build");
        let d = of(&c, &[&build]).unwrap().remove(0);
        assert!(!d.blocked);
        assert_eq!(d.blocking[0].title, "Get a license");

        // Once the build is done, nothing open blocks the license.
        c.upsert(&dep(&[], &["license"], Done, build)).unwrap();
        assert!(!of(&c, &[&license]).unwrap()[0].blocked);
    }

    #[test]
    fn finds_loops_through_blockers() {
        let c = cache();
        let db = container("personal", "d1");
        // a waits for b, b waits for c.
        for t in [
            dep(&["b"], &[], TaskStatus::Todo, task(&db, "a", "A")),
            dep(&["c"], &["a"], TaskStatus::Todo, task(&db, "b", "B")),
            dep(&[], &["b"], TaskStatus::Todo, task(&db, "c", "C")),
        ] {
            c.upsert(&t).unwrap();
        }
        let s = |id: &str| task(&db, id, "").source;
        // c blocked by a: a -> b -> c -> a.
        assert!(would_loop(&c, &s("c"), &s("a")).unwrap());
        assert!(would_loop(&c, &s("a"), &s("a")).unwrap());
        // a blocked by c as well: no loop.
        assert!(!would_loop(&c, &s("a"), &s("c")).unwrap());
    }
}
