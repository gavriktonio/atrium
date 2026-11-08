//! `lifehub-hub backup`: online SQLite backup with simple count-based retention.
//! Run nightly by `lifehub-backup.timer` (see deploy/).
//!
//! Runs are serialized by an exclusive lock on `<dir>/.lock`. Each run backs
//! up into its own exclusively created `.lifehub-*.partial` file and only
//! publishes it, under a name that is never overwritten, after the
//! integrity check passes. Pruning never touches partial files.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use chrono::{DateTime, Utc};
use lifehub_store::Db;

const PREFIX: &str = "lifehub-";
const SUFFIX: &str = ".sqlite";
const LOCK: &str = ".lock";

/// Backs up `db_path` into `dir` as `lifehub-<UTC timestamp>.sqlite` (with
/// `.N` before the suffix if that name is taken), then keeps only the newest
/// `keep` backups. Waits for any other run on `dir` to finish first. Returns
/// the new backup's path.
pub fn run(db_path: &Path, dir: &Path, keep: usize, now: DateTime<Utc>) -> anyhow::Result<PathBuf> {
    ensure!(keep >= 1, "--keep must be at least 1");
    ensure!(
        db_path.is_file(),
        "database {} does not exist",
        db_path.display()
    );
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let _lock = lock(dir)?;

    let partial = tempfile::Builder::new()
        .prefix(&format!(".{PREFIX}"))
        .suffix(".partial")
        .tempfile_in(dir)
        .with_context(|| format!("creating a temp file in {}", dir.display()))?;
    let db = Db::open(db_path).with_context(|| format!("opening {}", db_path.display()))?;
    db.backup_to(partial.path())
        .with_context(|| format!("backing up to {}", partial.path().display()))?;

    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let mut partial = partial;
    // Continue after the highest counter already used for this timestamp, so a
    // name freed by pruning is never reused (it would sort oldest).
    let mut n = next_counter(dir, &stamp)?;
    let dest = loop {
        let name = match n {
            0 => format!("{PREFIX}{stamp}{SUFFIX}"),
            n => format!("{PREFIX}{stamp}.{n}{SUFFIX}"),
        };
        let dest = dir.join(name);
        match partial.persist_noclobber(&dest) {
            Ok(_) => break dest,
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => {
                partial = e.file;
                n += 1;
            }
            Err(e) => {
                return Err(e.error).with_context(|| format!("publishing {}", dest.display()));
            }
        }
    };

    let removed = prune(dir, keep, &dest)?;
    tracing::info!(backup = %dest.display(), removed = removed.len(), "backup complete");
    Ok(dest)
}

/// Takes the exclusive backup lock for `dir`, blocking until it is free.
/// Released when the returned file is dropped.
fn lock(dir: &Path) -> anyhow::Result<File> {
    let path = dir.join(LOCK);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(file)
}

/// Sort key of a published backup name: (timestamp, collision counter).
fn backup_key(name: &str) -> Option<(&str, u32)> {
    let stem = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    match stem.split_once('.') {
        None => Some((stem, 0)),
        Some((stamp, n)) => Some((stamp, n.parse().ok()?)),
    }
}

/// The first collision counter after every published backup for `stamp`.
fn next_counter(dir: &Path, stamp: &str) -> anyhow::Result<u32> {
    let mut next = 0;
    for entry in std::fs::read_dir(dir)? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        if let Some((s, n)) = backup_key(&name)
            && s == stamp
        {
            next = next.max(n + 1);
        }
    }
    Ok(next)
}

/// Deletes all but the newest `keep` published backups. `newest` (the backup
/// this run just published) is always kept, even if the clock went backwards.
/// Partial files belong to a run in progress (or one that was killed) and are
/// never touched. Returns the deleted paths.
fn prune(dir: &Path, keep: usize, newest: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some((stamp, n)) = backup_key(&name)
            && entry.path() != newest
        {
            backups.push(((stamp.to_owned(), n), entry.path()));
        }
    }
    backups.sort();
    let excess = backups.len().saturating_sub(keep - 1);
    let mut removed = Vec::new();
    for (_, path) in backups.into_iter().take(excess) {
        std::fs::remove_file(&path)?;
        removed.push(path);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use chrono::TimeZone;

    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("lifehub.sqlite");
        Db::open(&db_path)
            .unwrap()
            .migrate(lifehub_store::outbox::MIGRATIONS)
            .unwrap();
        let dir = tmp.path().join("backups");
        std::fs::create_dir(&dir).unwrap();
        (tmp, db_path, dir)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn backs_up_and_keeps_the_newest() {
        let (_tmp, db_path, dir) = setup();
        std::fs::write(dir.join("unrelated.txt"), "keep me").unwrap();
        std::fs::write(dir.join(".lifehub-old.sqlite.partial"), "").unwrap();

        let mut last = PathBuf::new();
        for day in 1..=5 {
            let now = Utc.with_ymd_and_hms(2026, 11, day, 3, 30, 0).unwrap();
            last = run(&db_path, &dir, 3, now).unwrap();
        }

        assert_eq!(
            last.file_name().unwrap().to_str().unwrap(),
            "lifehub-20261105T033000Z.sqlite"
        );
        // Another run's partial file is never pruned.
        assert_eq!(
            names(&dir),
            [
                ".lifehub-old.sqlite.partial",
                ".lock",
                "lifehub-20261103T033000Z.sqlite",
                "lifehub-20261104T033000Z.sqlite",
                "lifehub-20261105T033000Z.sqlite",
                "unrelated.txt",
            ]
        );
        let report = lifehub_store::verify(&last).unwrap();
        assert_eq!(report.migrations.len(), 2);
    }

    #[test]
    fn refuses_a_missing_database() {
        let tmp = tempfile::tempdir().unwrap();
        let err = run(&tmp.path().join("nope.sqlite"), tmp.path(), 14, Utc::now()).unwrap_err();
        assert!(err.to_string().contains("does not exist"));
        assert!(!tmp.path().join("nope.sqlite").exists());
    }

    #[test]
    fn same_timestamp_gets_a_new_name_and_sorts_after() {
        let (_tmp, db_path, dir) = setup();
        let now = Utc.with_ymd_and_hms(2026, 11, 5, 3, 30, 0).unwrap();
        let first = run(&db_path, &dir, 14, now).unwrap();
        let second = run(&db_path, &dir, 14, now).unwrap();
        let third = run(&db_path, &dir, 2, now).unwrap();
        assert_ne!(first, second);
        assert!(
            third
                .to_str()
                .unwrap()
                .ends_with("lifehub-20261105T033000Z.2.sqlite")
        );
        // keep = 2 dropped the oldest, the unsuffixed name.
        assert_eq!(
            names(&dir),
            [
                ".lock",
                "lifehub-20261105T033000Z.1.sqlite",
                "lifehub-20261105T033000Z.2.sqlite",
            ]
        );
    }

    fn rows(path: &Path) -> i64 {
        Db::open(path)
            .unwrap()
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_name_freed_by_pruning_is_not_reused() {
        let (_tmp, db_path, dir) = setup();
        let db = Db::open(&db_path).unwrap();
        db.conn()
            .unwrap()
            .execute_batch("CREATE TABLE t (x INTEGER);")
            .unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 5, 3, 30, 0).unwrap();
        let mut last = PathBuf::new();
        for i in 1..=4 {
            db.conn()
                .unwrap()
                .execute("INSERT INTO t VALUES (?1)", [i])
                .unwrap();
            last = run(&db_path, &dir, 2, now).unwrap();
        }
        // The 4th run must not reuse the unsuffixed name pruned by the 3rd,
        // which would sort oldest and be pruned straight away.
        assert!(last.ends_with("lifehub-20261105T033000Z.3.sqlite"));
        assert!(last.exists());
        assert_eq!(rows(&last), 4);
        assert_eq!(
            names(&dir),
            [
                ".lock",
                "lifehub-20261105T033000Z.2.sqlite",
                "lifehub-20261105T033000Z.3.sqlite",
            ]
        );
    }

    #[test]
    fn the_new_backup_survives_a_clock_that_went_backwards() {
        let (_tmp, db_path, dir) = setup();
        run(
            &db_path,
            &dir,
            1,
            Utc.with_ymd_and_hms(2026, 11, 5, 3, 30, 0).unwrap(),
        )
        .unwrap();
        let older = Utc.with_ymd_and_hms(2026, 11, 4, 3, 30, 0).unwrap();
        let last = run(&db_path, &dir, 1, older).unwrap();
        assert!(last.exists());
        assert_eq!(names(&dir), [".lock", "lifehub-20261104T033000Z.sqlite"]);
    }

    #[test]
    fn overlapping_runs_with_identical_timestamps_all_publish_checked_backups() {
        let (_tmp, db_path, dir) = setup();
        let now = Utc.with_ymd_and_hms(2026, 11, 5, 3, 30, 0).unwrap();
        let runs = 6;
        let barrier = Arc::new(Barrier::new(runs));
        let handles: Vec<_> = (0..runs)
            .map(|_| {
                let (db_path, dir, barrier) = (db_path.clone(), dir.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    run(&db_path, &dir, 14, now).unwrap()
                })
            })
            .collect();
        let mut published: Vec<PathBuf> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        published.sort();
        published.dedup();
        assert_eq!(published.len(), runs, "every run got its own file");
        for path in &published {
            assert_eq!(lifehub_store::verify(path).unwrap().migrations.len(), 2);
        }
        let leftovers: Vec<String> = names(&dir)
            .into_iter()
            .filter(|n| n.ends_with(".partial") || n.contains("-journal"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn waits_for_the_lock() {
        let (_tmp, db_path, dir) = setup();
        let held = lock(&dir).unwrap();
        let handle = {
            let (db_path, dir) = (db_path.clone(), dir.clone());
            std::thread::spawn(move || run(&db_path, &dir, 14, Utc::now()).unwrap())
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(!handle.is_finished(), "backup ran while the lock was held");
        assert!(names(&dir).iter().all(|n| !n.starts_with(PREFIX)));
        drop(held);
        let path = handle.join().unwrap();
        lifehub_store::verify(&path).unwrap();
    }

    #[test]
    fn backup_key_parses_published_names_only() {
        assert_eq!(
            backup_key("lifehub-20261105T033000Z.sqlite"),
            Some(("20261105T033000Z", 0))
        );
        assert_eq!(
            backup_key("lifehub-20261105T033000Z.12.sqlite"),
            Some(("20261105T033000Z", 12))
        );
        assert_eq!(backup_key(".lifehub-abc.partial"), None);
        assert_eq!(backup_key("lifehub-x.y.sqlite"), None);
        assert_eq!(backup_key("unrelated.txt"), None);
    }
}
