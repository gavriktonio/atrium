//! `edge.yaml` (in the app's config directory) and the cached form options.
//! The hub token is not in here: it lives in the OS keychain (or the
//! `ATRIUM_EDGE_TOKEN` env var during development).

use std::path::Path;

use atrium_core::api::FormOptions;
use serde::{Deserialize, Serialize};

use crate::applemail::WorkMailSettings;
use crate::chat::ChatSettings;
use crate::handoff::HandoffSettings;
use crate::openwhispr::MeetingNoteSettings;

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
    /// The "Start chat" popup.
    pub chat: ChatSettings,
    /// Handing tasks off to T3 (ADR 0023); its models and `t3` are `chat`'s.
    pub handoff: HandoffSettings,
    /// The OpenWhispr watcher: meeting notes into the Inbox (M5).
    pub meeting_notes: MeetingNoteSettings,
    /// Work mail from Apple Mail, classified on the Mac (M8).
    pub work_mail: WorkMailSettings,
    /// The gate other machines reach this machine's Ollama through.
    pub ollama_gate: OllamaGateSettings,
}

/// `ollama_gate` in `edge.yaml`: the hub reaches this machine's Ollama
/// through the gate (`ollama_gate.rs`), which passes on only inference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OllamaGateSettings {
    /// Where the gate listens; empty turns it off. Loopback: `tailscale
    /// serve` publishes it on the tailnet.
    pub listen: String,
    /// This machine's Ollama.
    pub ollama_url: String,
}

impl Default for OllamaGateSettings {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:11435".into(),
            ollama_url: "http://127.0.0.1:11434".into(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hub_url: None,
            hotkey: "Ctrl+Alt+T".into(),
            context_chars: 1_500,
            selection_chars: 10_000,
            chat: ChatSettings::default(),
            handoff: HandoffSettings::default(),
            meeting_notes: MeetingNoteSettings::default(),
            work_mail: WorkMailSettings::default(),
            ollama_gate: OllamaGateSettings::default(),
        }
    }
}

/// Written on first run so the file is easy to find and edit.
pub const TEMPLATE: &str = "\
# atrium edge app settings. The hub token is stored in the keychain:
#   macOS: security add-generic-password -U -s atrium -a hub-token -w '<token>'
hub_url: http://hermes-live:7410
hotkey: Ctrl+Alt+T
context_chars: 1500
selection_chars: 10000
# The Start chat popup. Each model is a T3 provider instance and model slug;
# chats start as T3 threads in chat.t3.project. Defaults:
#   models: Opus (claudeAgent), Sol (codex), Sonnet (claudeAgent),
#           Qwen (pi, or piLite without T3's tools: the popup's T3 tools switch)
#   t3: { command: ~/.t3/bin/t3, project: ~/Atrium/chats }
# Hand off (H on a task) uses the same models and t3; handoff.targets maps a
# project to its repository (Settings → Capture and keys → Hand off to T3).
# meeting_notes: finished OpenWhispr notes go to the Inbox (read-only), and a
#   note being recorded gets its Notion meeting's attendees, by name, through
#   OpenWhispr's local API (attendees). Defaults: { enabled: true,
#   db: ~/Library/Application Support/open-whispr/transcriptions.db, attendees: true }
# work_mail: work email from Apple Mail, classified on this Mac; bodies stay
#   here (Settings → Capture and keys → Work mail). Off until an account is chosen.
# ollama_gate: other machines reach this machine's Ollama only through it,
#   for inference (docs/deploy.md). Defaults:
#   { listen: 127.0.0.1:11435, ollama_url: http://127.0.0.1:11434 }
chat:
  hotkey: Ctrl+Alt+C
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
        s.validate()?;
        Ok(s)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.hotkey.trim().is_empty() {
            return Err("hotkey is empty".into());
        }
        self.chat.validate()?;
        self.handoff.validate()?;
        if self.chat.hotkey.trim() == self.hotkey.trim() {
            return Err("chat.hotkey is the same as hotkey".into());
        }
        if self.selection_chars == 0 {
            return Err("selection_chars is 0".into());
        }
        if let Some(url) = &self.hub_url
            && !(url.starts_with("http://") || url.starts_with("https://"))
        {
            return Err(format!("hub_url {url:?} is not an http(s) address"));
        }
        let ollama = &self.ollama_gate.ollama_url;
        if !(ollama.starts_with("http://") || ollama.starts_with("https://")) {
            return Err(format!(
                "ollama_gate.ollama_url {ollama:?} is not an http(s) address"
            ));
        }
        Ok(())
    }

    /// Writes the settings to `path` (the app's Settings screen saves them
    /// here). Comments in the file are not kept.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let yaml = serde_yaml_ng::to_string(self).map_err(|e| e.to_string())?;
        let out = format!("{SAVED_HEADER}{yaml}");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, out).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The first lines of a file the Settings screen wrote.
const SAVED_HEADER: &str = "\
# atrium edge app settings, saved by Atrium (Settings → Capture). Edit them
# there; the hub token is kept in the keychain, not here.
";

/// Sets `hub_url` in the settings file (from pairing), keeping the rest of
/// the file and its comments as they are.
pub fn save_hub_url(path: &Path, url: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let line = format!(
        "hub_url: {}",
        serde_json::to_string(url).map_err(|e| e.to_string())?
    );
    let mut found = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| {
            if l.starts_with("hub_url:") {
                found = true;
                line.clone()
            } else {
                l.to_owned()
            }
        })
        .collect();
    if !found {
        lines.push(line);
    }
    let out = lines.join("\n") + "\n";
    let parsed = Settings::from_yaml(&out)?;
    if parsed.hub_url.as_deref() != Some(url) {
        return Err("cannot set hub_url in the settings file".into());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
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
        assert!(Settings::from_yaml("chat: { hotkey: Ctrl+Alt+T }").is_err());
        assert!(Settings::from_yaml("chat: { models: [] }").is_err());
    }

    #[test]
    fn chat_settings_merge_with_defaults() {
        let s = Settings::from_yaml("chat:\n  default_model: Sonnet\n  t3: { project: ~/chats }\n")
            .unwrap();
        assert_eq!(s.chat.default_label(), "Sonnet");
        assert_eq!(s.chat.t3.project, "~/chats");
        assert_eq!(s.chat.t3.command, ChatSettings::default().t3.command);
        assert_eq!(s.chat.hotkey, "Ctrl+Alt+C");
        assert_eq!(s.chat.models, ChatSettings::default().models);
    }

    #[test]
    fn pairing_sets_the_hub_url_and_keeps_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.yaml");
        Settings::load_or_create(&path).unwrap();
        save_hub_url(&path, "http://100.64.0.1:7410").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# atrium edge app settings"), "{text}");
        let s = Settings::load_or_create(&path).unwrap();
        assert_eq!(s.hub_url.as_deref(), Some("http://100.64.0.1:7410"));
        assert_eq!(s.hotkey, "Ctrl+Alt+T");
        let fresh = dir.path().join("new/edge.yaml");
        save_hub_url(&fresh, "http://h:1").unwrap();
        assert_eq!(
            Settings::load_or_create(&fresh).unwrap().hub_url.as_deref(),
            Some("http://h:1")
        );
    }

    #[test]
    fn saved_settings_read_back_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.yaml");
        let mut s = Settings::from_yaml(TEMPLATE).unwrap();
        s.hotkey = "CmdOrCtrl+Shift+T".into();
        s.context_chars = 800;
        s.chat.default_model = "Sol".into();
        s.save(&path).unwrap();
        assert_eq!(Settings::load_or_create(&path).unwrap(), s);
        save_hub_url(&path, "http://h:2").unwrap();
        assert_eq!(Settings::load_or_create(&path).unwrap().hotkey, s.hotkey);

        s.chat.hotkey = s.hotkey.clone();
        assert!(s.save(&path).is_err(), "the same hotkey twice");
        assert_eq!(Settings::load_or_create(&path).unwrap().context_chars, 800);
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
