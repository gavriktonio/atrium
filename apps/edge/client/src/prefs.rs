//! How the dashboard shows projects (a shorter name, an icon, a colour, a
//! group) and its display settings (theme, rows, Today's sections, ...).
//! Nothing here changes Notion.
//!
//! Archiving is not here: the hub keeps it, so every device and agent
//! hides the same projects (`projects.update`, ADR 0020). Projects
//! archived on this device before that are handed to the hub once with
//! [`take_archived`].
//!
//! The other project settings are meant to live on the hub too. Until the
//! hub has a preferences API they are kept on this device ([`FilePrefs`]);
//! the UI only sees [`PrefsStore`], which a hub-backed store can implement
//! later (ADR 0018).

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use atrium_core::model::{AccountId, ProjectId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The colour slots a project can take (`--p1` to `--p8` in the UI).
pub const COLORS: u8 = 8;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default)]
    pub projects: BTreeMap<ProjectId, ProjectPrefs>,
    /// Groups of projects inside an account, in the order shown.
    #[serde(default)]
    pub groups: Vec<ProjectGroup>,
    /// The dashboard's own settings, as the UI keeps them.
    #[serde(default)]
    pub ui: Map<String, Value>,
    /// Where these are kept: `device` (this app's data folder) or `hub`.
    #[serde(default = "device")]
    pub kept: String,
}

fn device() -> String {
    "device".into()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPrefs {
    /// The name Atrium shows instead of Notion's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// One of the UI's icon names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A colour slot, 1 to [`COLORS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
    /// A [`ProjectGroup`] id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Archived on this device, from before the hub kept archiving; read
    /// only to hand it to the hub ([`take_archived`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl ProjectPrefs {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectGroup {
    pub id: String,
    pub name: String,
    pub account: AccountId,
}

impl Prefs {
    /// Trims names, drops values out of range, groups without a name or
    /// with a repeated id, and references to groups that do not exist.
    pub fn cleaned(mut self) -> Self {
        let mut ids = HashSet::new();
        self.groups.retain_mut(|g| {
            g.name = g.name.trim().chars().take(60).collect();
            !g.id.is_empty() && !g.name.is_empty() && ids.insert(g.id.clone())
        });
        for p in self.projects.values_mut() {
            p.alias = p
                .alias
                .take()
                .map(|a| a.trim().chars().take(60).collect::<String>())
                .filter(|a| !a.is_empty());
            p.icon = p.icon.take().filter(|i| {
                !i.is_empty()
                    && i.len() <= 24
                    && i.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            });
            p.color = p.color.filter(|c| (1..=COLORS).contains(c));
            p.group = p.group.take().filter(|g| ids.contains(g));
        }
        self.projects.retain(|_, p| !p.is_default());
        self
    }
}

/// Hands the projects archived on this device before the hub kept
/// archiving to `hand_over` (which queues them for the hub), and clears
/// each one it took. One it refuses stays, for the next start. Answers how
/// many were handed over; nothing is saved when there were none.
pub fn take_archived(
    store: &dyn PrefsStore,
    mut hand_over: impl FnMut(&ProjectId) -> io::Result<()>,
) -> io::Result<usize> {
    let mut prefs = store.load();
    let mut taken = 0;
    for (id, p) in prefs.projects.iter_mut().filter(|(_, p)| p.archived) {
        match hand_over(id) {
            Ok(()) => {
                p.archived = false;
                taken += 1;
            }
            Err(e) => {
                tracing::warn!(project = %id, error = %e, "cannot hand an archived project to the hub")
            }
        }
    }
    if taken > 0 {
        store.save(prefs)?;
    }
    Ok(taken)
}

/// Where the preferences are kept.
pub trait PrefsStore: Send + Sync {
    fn load(&self) -> Prefs;
    /// Saves them (cleaned) and answers with what was saved.
    fn save(&self, prefs: Prefs) -> io::Result<Prefs>;
}

/// Preferences in one JSON file in the app's data folder.
pub struct FilePrefs {
    path: PathBuf,
    /// One save at a time, so a write is never interleaved.
    lock: Mutex<()>,
}

impl FilePrefs {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }
}

impl PrefsStore for FilePrefs {
    /// An unreadable file counts as empty (and is overwritten on save).
    fn load(&self) -> Prefs {
        let _guard = self.lock.lock().expect("prefs lock");
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice::<Prefs>(&b)
                .map(Prefs::cleaned)
                .unwrap_or_else(|e| {
                    tracing::warn!(path = %self.path.display(), error = %e, "unreadable preferences");
                    Prefs::default()
                }),
            Err(_) => Prefs::default(),
        }
        .with_kept()
    }

    fn save(&self, prefs: Prefs) -> io::Result<Prefs> {
        let _guard = self.lock.lock().expect("prefs lock");
        let prefs = prefs.cleaned().with_kept();
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&prefs)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(prefs)
    }
}

impl Prefs {
    fn with_kept(mut self) -> Self {
        self.kept = device();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preferences_round_trip_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let store = FilePrefs::new(dir.path().join("prefs.json"));
        assert_eq!(store.load(), Prefs::default().with_kept());
        let prefs: Prefs = serde_json::from_value(json!({
            "projects": {
                "xr": { "alias": "  XR  ", "icon": "headset", "color": 3, "group": "g1" },
                "old": { "archived": true, "group": "nope" },
                "plain": { "alias": " ", "icon": "../evil", "color": 12 },
            },
            "groups": [
                { "id": "g1", "name": " Products ", "account": "personal" },
                { "id": "g1", "name": "Again", "account": "personal" },
                { "id": "g2", "name": "", "account": "work" },
            ],
            "ui": { "theme": "dark", "rows": "compact" },
        }))
        .unwrap();
        let saved = store.save(prefs).unwrap();
        assert_eq!(saved, store.load());
        assert_eq!(saved.groups.len(), 1);
        assert_eq!(saved.groups[0].name, "Products");
        let xr = &saved.projects["xr"];
        assert_eq!(
            (
                xr.alias.as_deref(),
                xr.icon.as_deref(),
                xr.color,
                xr.group.as_deref()
            ),
            (Some("XR"), Some("headset"), Some(3), Some("g1"))
        );
        assert!(saved.projects["old"].archived);
        assert_eq!(
            saved.projects["old"].group, None,
            "an unknown group is dropped"
        );
        assert!(
            !saved.projects.contains_key("plain"),
            "nothing valid was left"
        );
        assert_eq!(saved.ui["theme"], "dark");
        assert_eq!(saved.kept, "device");
    }

    #[test]
    fn archiving_kept_on_the_device_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = FilePrefs::new(dir.path().join("prefs.json"));
        let prefs: Prefs = serde_json::from_value(json!({
            "projects": {
                "old": { "archived": true },
                "xr": { "archived": true, "alias": "XR" },
                "live": { "icon": "star" },
            },
        }))
        .unwrap();
        store.save(prefs).unwrap();
        // One cannot be queued: it stays for the next start.
        let mut seen = Vec::new();
        let n = take_archived(&store, |id| {
            seen.push(id.clone());
            if id == "xr" {
                Err(io::Error::other("disk full"))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!((n, seen), (1, vec!["old".to_owned(), "xr".to_owned()]));
        let left = store.load();
        assert!(!left.projects.contains_key("old"), "nothing else was set");
        assert!(left.projects["xr"].archived);
        let mut seen = Vec::new();
        let n = take_archived(&store, |id| {
            seen.push(id.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!((n, seen), (1, vec!["xr".to_owned()]));
        let left = store.load();
        assert_eq!(left.projects["xr"].alias.as_deref(), Some("XR"));
        assert!(left.projects.values().all(|p| !p.archived));
        assert_eq!(take_archived(&store, |_| Ok(())).unwrap(), 0);
    }

    #[test]
    fn an_unreadable_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, "{").unwrap();
        let store = FilePrefs::new(path);
        assert!(store.load().projects.is_empty());
        store.save(Prefs::default()).unwrap();
    }
}
