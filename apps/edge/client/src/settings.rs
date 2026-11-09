//! `edge.yaml` (in the app's config directory) and the cached form options.
//! The hub token is not in here: it lives in the OS keychain (or the
//! `LIFEHUB_EDGE_TOKEN` env var during development).

use std::path::Path;

use lifehub_core::api::FormOptions;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// e.g. `http://hermes-live:7410`. Without it every capture is queued.
    pub hub_url: Option<String>,
    /// Global shortcut, in Tauri's syntax (`Ctrl+Alt+T`, `CmdOrCtrl+Shift+L`).
    pub hotkey: String,
    /// Characters of surrounding text to send on each side of the selection.
    pub context_chars: usize,
    /// Longest selection to send, in characters.
    pub selection_chars: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hub_url: None,
            hotkey: "Ctrl+Alt+T".into(),
            context_chars: 1_500,
            selection_chars: 10_000,
        }
    }
}

/// Written on first run so the file is easy to find and edit.
pub const TEMPLATE: &str = "\
# lifehub edge app settings. The hub token is stored in the keychain:
#   macOS: security add-generic-password -U -s lifehub -a hub-token -w '<token>'
hub_url: http://hermes-live:7410
hotkey: Ctrl+Alt+T
context_chars: 1500
selection_chars: 10000
";

impl Settings {
    /// Reads `path`, writing [`TEMPLATE`] there first if it does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(path, TEMPLATE).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_yaml(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn from_yaml(text: &str) -> Result<Self, String> {
        let s: Self = serde_yaml_ng::from_str(text).map_err(|e| e.to_string())?;
        if s.hotkey.trim().is_empty() {
            return Err("hotkey is empty".into());
        }
        Ok(s)
    }
}

/// The last form options from the hub, for captures made offline.
pub fn load_options(path: &Path) -> Option<FormOptions> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_options(path: &Path, options: &FormOptions) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(options)?)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_and_first_run_writes_it() {
        let s = Settings::from_yaml(TEMPLATE).unwrap();
        assert_eq!(s.hub_url.as_deref(), Some("http://hermes-live:7410"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/edge.yaml");
        assert_eq!(Settings::load_or_create(&path).unwrap(), s);
        assert!(path.exists());
    }

    #[test]
    fn missing_fields_default_and_unknown_ones_fail() {
        assert_eq!(Settings::from_yaml("{}").unwrap(), Settings::default());
        assert!(Settings::from_yaml("hub: x").is_err());
        assert!(Settings::from_yaml("hotkey: ' '").is_err());
    }

    #[test]
    fn options_cache_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("options.json");
        assert!(load_options(&path).is_none());
        let opts = FormOptions {
            me: Some("anton".into()),
            ..FormOptions::default()
        };
        save_options(&path, &opts).unwrap();
        assert_eq!(load_options(&path).unwrap().me.as_deref(), Some("anton"));
    }
}
