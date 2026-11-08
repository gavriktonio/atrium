//! `lifehub-hub backup`: online SQLite backup with simple count-based retention.
//! Run nightly by `lifehub-backup.timer` (see deploy/).

use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use chrono::{DateTime, Utc};
use lifehub_store::Db;

const PREFIX: &str = "lifehub-";
const SUFFIX: &str = ".sqlite";

/// Backs up `db_path` into `dir` as `lifehub-<UTC timestamp>.sqlite`, then
/// keeps only the newest `keep` backups. Returns the new backup's path.
pub fn run(db_path: &Path, dir: &Path, keep: usize, now: DateTime<Utc>) -> anyhow::Result<PathBuf> {
    ensure!(keep >= 1, "--keep must be at least 1");
    ensure!(
        db_path.is_file(),
        "database {} does not exist",
        db_path.display()
    );
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;

    let name = format!("{PREFIX}{}{SUFFIX}", now.format("%Y%m%dT%H%M%SZ"));
    let partial = dir.join(format!(".{name}.partial"));
    let dest = dir.join(&name);
    let _ = std::fs::remove_file(&partial);

    let db = Db::open(db_path).with_context(|| format!("opening {}", db_path.display()))?;
    db.backup_to(&partial)
        .with_context(|| format!("backing up to {}", partial.display()))?;
    std::fs::rename(&partial, &dest)?;

    let removed = prune(dir, keep)?;
    tracing::info!(backup = %dest.display(), removed = removed.len(), "backup complete");
    Ok(dest)
}

/// Deletes all but the newest `keep` backups (by their sortable names) and
/// any leftover partial files. Returns the deleted paths.
fn prune(dir: &Path, keep: usize) -> anyhow::Result<Vec<PathBuf>> {
    let mut backups = Vec::new();
    let mut removed = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with(&format!(".{PREFIX}")) && name.ends_with(".partial") {
            std::fs::remove_file(&path)?;
            removed.push(path);
        } else if name.starts_with(PREFIX) && name.ends_with(SUFFIX) {
            backups.push(path);
        }
    }
    backups.sort();
    let excess = backups.len().saturating_sub(keep);
    for path in backups.into_iter().take(excess) {
        std::fs::remove_file(&path)?;
        removed.push(path);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn backs_up_and_keeps_the_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("lifehub.sqlite");
        Db::open(&db_path)
            .unwrap()
            .migrate(lifehub_store::outbox::MIGRATIONS)
            .unwrap();
        let dir = tmp.path().join("backups");
        std::fs::create_dir(&dir).unwrap();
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
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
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
}
