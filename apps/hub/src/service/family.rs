//! Parent tasks and subtasks (ADR 0022): a task's `parent`, `subtasks`,
//! `progress` and `next`, from the task cache. The hub counts progress
//! because the open-task lists clients read leave done subtasks out.
//!
//! A subtask is in its parent's database (Notion's sub-items are a
//! self-relation), so every link is an `external_id` in the task's own
//! container. Subtasks the cache does not have (not synced yet, or gone)
//! are listed by ref but neither counted nor picked as next.

use std::collections::{HashMap, HashSet};

use atrium_core::api::{TaskLink, TaskProgress, task_ref};
use atrium_core::model::{SourceRef, Task, TaskStatus};

use crate::tasks::{Cache, MAX_DEPTH};

/// What a task says about its parent and subtasks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Family {
    pub parent: Option<TaskLink>,
    pub subtasks: Vec<TaskLink>,
    pub progress: Option<TaskProgress>,
    pub next: Option<TaskLink>,
}

fn at(near: &SourceRef, id: &str) -> SourceRef {
    SourceRef {
        container: near.container.clone(),
        external_id: id.to_owned(),
    }
}

fn subs(t: &Task) -> impl Iterator<Item = SourceRef> + '_ {
    t.subtasks.iter().map(|id| at(&t.source, id))
}

fn closed(t: &Task) -> bool {
    matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// The tasks a family reads, and their keys.
struct Tree {
    known: HashMap<SourceRef, Task>,
    keys: HashMap<SourceRef, String>,
}

impl Tree {
    /// Its subtasks the cache has, in order, leaving out any on `path`
    /// (a relation that loops).
    fn kids(&self, t: &Task, path: &[SourceRef]) -> Vec<&Task> {
        if path.len() >= MAX_DEPTH {
            return Vec::new();
        }
        subs(t)
            .filter(|s| !path.contains(s))
            .filter_map(|s| self.known.get(&s))
            .collect()
    }

    /// Done and all of the tasks at the ends of `t`'s tree, `t` itself
    /// when it has no subtasks.
    fn tally(&self, t: &Task, path: &mut Vec<SourceRef>) -> TaskProgress {
        path.push(t.source.clone());
        let kids = self.kids(t, path);
        let mut p = TaskProgress::default();
        if kids.is_empty() {
            p = TaskProgress {
                done: usize::from(closed(t)),
                total: 1,
            };
        } else {
            for k in kids {
                let q = self.tally(k, path);
                p.done += q.done;
                p.total += q.total;
            }
            if closed(t) {
                p.done = p.total;
            }
        }
        path.pop();
        p
    }

    fn progress(&self, t: &Task, path: &mut Vec<SourceRef>) -> Option<TaskProgress> {
        path.push(t.source.clone());
        let kids = self.kids(t, path);
        let out = (!kids.is_empty()).then(|| {
            kids.into_iter()
                .map(|k| self.tally(k, path))
                .fold(TaskProgress::default(), |a, b| TaskProgress {
                    done: a.done + b.done,
                    total: a.total + b.total,
                })
        });
        path.pop();
        out
    }

    /// The subtask to do next: an open one in progress without subtasks
    /// of its own, else the first open one; one with subtasks gives its
    /// own next one, or itself.
    fn next<'a>(&'a self, t: &'a Task, path: &mut Vec<SourceRef>) -> Option<&'a Task> {
        path.push(t.source.clone());
        let open: Vec<&Task> = self
            .kids(t, path)
            .into_iter()
            .filter(|k| !closed(k))
            .collect();
        let pick = open
            .iter()
            .find(|k| k.status == Some(TaskStatus::InProgress) && self.kids(k, path).is_empty())
            .or(open.first())
            .copied();
        let out = pick.map(|p| {
            if self.kids(p, path).is_empty() {
                p
            } else {
                self.next(p, path).unwrap_or(p)
            }
        });
        path.pop();
        out
    }

    fn link(&self, s: &SourceRef) -> TaskLink {
        let t = self.known.get(s);
        TaskLink {
            task_ref: task_ref(s),
            key: self.keys.get(s).cloned(),
            title: t.map(|t| t.title.clone()).unwrap_or_default(),
            status: t.and_then(|t| t.status.clone()),
            size: t.and_then(|t| t.size),
            due: t.and_then(|t| t.due),
            progress: t.and_then(|t| self.progress(t, &mut Vec::new())),
        }
    }
}

/// The family of each of `tasks`, in order.
pub fn of(cache: &Cache, tasks: &[&Task]) -> anyhow::Result<Vec<Family>> {
    if tasks
        .iter()
        .all(|t| t.parent.is_none() && t.subtasks.is_empty())
    {
        return Ok(vec![Family::default(); tasks.len()]);
    }
    let mut known: HashMap<SourceRef, Task> = tasks
        .iter()
        .map(|t| (t.source.clone(), (*t).clone()))
        .collect();
    let parents: Vec<SourceRef> = tasks
        .iter()
        .filter_map(|t| t.parent.as_deref().map(|p| at(&t.source, p)))
        .filter(|s| !known.contains_key(s))
        .collect();
    known.extend(cache.get_many(&parents)?);
    // Everything under the tasks and their parents, a level at a time.
    let mut seen: HashSet<SourceRef> = HashSet::new();
    let mut level: Vec<SourceRef> = tasks
        .iter()
        .map(|t| t.source.clone())
        .chain(parents)
        .collect();
    for _ in 0..=MAX_DEPTH {
        level.retain(|s| seen.insert(s.clone()));
        let below: Vec<SourceRef> = level
            .iter()
            .filter_map(|s| known.get(s))
            .flat_map(subs)
            .filter(|s| !seen.contains(s))
            .collect();
        if below.is_empty() {
            break;
        }
        let missing: Vec<&SourceRef> = below.iter().filter(|s| !known.contains_key(s)).collect();
        known.extend(cache.get_many(missing)?);
        level = below;
    }
    let linked: Vec<SourceRef> = tasks
        .iter()
        .flat_map(|t| t.parent.iter().map(|p| at(&t.source, p)).chain(subs(t)))
        .chain(known.keys().cloned())
        .collect();
    let keys = cache.keys_of(&linked)?;
    let tree = Tree { known, keys };
    Ok(tasks
        .iter()
        .map(|t| {
            let mut path = Vec::new();
            Family {
                parent: t.parent.as_deref().map(|p| tree.link(&at(&t.source, p))),
                subtasks: subs(t).map(|s| tree.link(&s)).collect(),
                progress: tree.progress(t, &mut path),
                next: if closed(t) {
                    None
                } else {
                    tree.next(t, &mut path).map(|n| tree.link(&n.source))
                },
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::tests::{cache, container, task};

    fn tree(parent: Option<&str>, kids: &[&str], status: TaskStatus, mut t: Task) -> Task {
        t.parent = parent.map(str::to_owned);
        t.subtasks = kids.iter().map(|k| (*k).to_owned()).collect();
        t.status = Some(status);
        t
    }

    #[test]
    fn counts_the_ends_of_the_tree_and_picks_the_next_one() {
        let c = cache();
        let db = container("personal", "d1");
        use TaskStatus::*;
        // trip: [pass (done), bags: [charger (in progress), adapter], taxi]
        for t in [
            tree(
                None,
                &["pass", "bags", "taxi"],
                InProgress,
                task(&db, "trip", "Pack for the trip"),
            ),
            tree(Some("trip"), &[], Done, task(&db, "pass", "Passport")),
            tree(
                Some("trip"),
                &["charger", "adapter"],
                Todo,
                task(&db, "bags", "Bags"),
            ),
            tree(Some("bags"), &[], Todo, task(&db, "charger", "Charger")),
            tree(
                Some("bags"),
                &[],
                InProgress,
                task(&db, "adapter", "Adapter"),
            ),
            tree(Some("trip"), &[], Todo, task(&db, "taxi", "Taxi")),
        ] {
            c.upsert(&t).unwrap();
        }
        let get = |id: &str| c.get(&at(&task(&db, "x", "").source, id)).unwrap().unwrap();
        let trip = get("trip");
        let f = of(&c, &[&trip]).unwrap().remove(0);
        assert_eq!(f.progress, Some(TaskProgress { done: 1, total: 4 }));
        assert_eq!(
            f.subtasks
                .iter()
                .map(|l| l.title.as_str())
                .collect::<Vec<_>>(),
            ["Passport", "Bags", "Taxi"]
        );
        assert_eq!(
            f.subtasks[1].progress,
            Some(TaskProgress { done: 0, total: 2 })
        );
        // No open leaf in progress at the top: the first open one, Bags,
        // gives its own next one, the one in progress.
        assert_eq!(f.next.unwrap().title, "Adapter");

        let adapter = get("adapter");
        let f = of(&c, &[&adapter]).unwrap().remove(0);
        assert_eq!(f.parent.as_ref().unwrap().title, "Bags");
        assert_eq!(
            f.parent.unwrap().progress,
            Some(TaskProgress { done: 0, total: 2 })
        );
        assert_eq!((f.progress, f.next), (None, None));

        // A closed subtask counts all of its own as done.
        c.upsert(&tree(
            Some("trip"),
            &["charger", "adapter"],
            Cancelled,
            get("bags"),
        ))
        .unwrap();
        let f = of(&c, &[&get("trip")]).unwrap().remove(0);
        assert_eq!(f.progress, Some(TaskProgress { done: 3, total: 4 }));
        assert_eq!(f.next.unwrap().title, "Taxi");
    }

    #[test]
    fn a_loop_or_a_missing_subtask_does_not_hang_or_count() {
        let c = cache();
        let db = container("personal", "d1");
        c.upsert(&tree(
            Some("b"),
            &["b", "gone"],
            TaskStatus::Todo,
            task(&db, "a", "A"),
        ))
        .unwrap();
        c.upsert(&tree(
            Some("a"),
            &["a"],
            TaskStatus::Done,
            task(&db, "b", "B"),
        ))
        .unwrap();
        let a = c.get(&task(&db, "a", "").source).unwrap().unwrap();
        let f = of(&c, &[&a]).unwrap().remove(0);
        assert_eq!(f.progress, Some(TaskProgress { done: 1, total: 1 }));
        assert_eq!(f.subtasks.len(), 2);
        assert_eq!(f.subtasks[1].title, "");
        assert_eq!(f.next, None);
    }
}
