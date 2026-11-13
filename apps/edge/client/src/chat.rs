//! "Start chat" from a capture: `chat:` in `edge.yaml` (the hotkey, the
//! models the popup offers and where T3 starts the thread), the surfaces a
//! chat can go to, and the first message, built from the user's
//! instructions and the captured text.

use std::path::Path;

use atrium_core::capture::CapturePayload;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatSettings {
    /// Global shortcut for the chat popup, in Tauri's syntax.
    pub hotkey: String,
    /// The model picked when the popup opens: a `label` from `models`.
    pub default_model: String,
    pub models: Vec<ChatModel>,
    pub t3: T3Settings,
}

/// One entry of the popup's model picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatModel {
    pub label: String,
    /// T3 provider instance: `claudeAgent`, `codex`, `pi`, ...
    pub provider: String,
    /// The provider's model slug (`t3 thread start --model`).
    pub model: String,
    /// A T3 provider instance that runs the same model without T3's tools
    /// layer (`piLite`, see docs/chat.md). With one, the popup offers a
    /// "T3 tools" switch; without, the model always gets T3's tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lite_provider: Option<String>,
}

impl ChatModel {
    /// The provider instance to start the thread on.
    pub fn provider_for(&self, t3_tools: bool) -> &str {
        match &self.lite_provider {
            Some(lite) if !t3_tools => lite,
            _ => &self.provider,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct T3Settings {
    /// The `t3` command; a leading `~/` is the home folder.
    pub command: String,
    /// The folder of the T3 project new chats start in.
    pub project: String,
    /// The `chat.models` label that is T3's own default model on this
    /// machine. Hand-offs start it without `--provider` and `--model`, so
    /// T3's default options apply too, its effort among them; empty always
    /// names the model.
    pub default_model: String,
}

impl Default for ChatSettings {
    fn default() -> Self {
        let model = |label: &str, provider: &str, model: &str| ChatModel {
            label: label.into(),
            provider: provider.into(),
            model: model.into(),
            lite_provider: None,
        };
        Self {
            hotkey: "Ctrl+Alt+C".into(),
            default_model: "Opus".into(),
            models: {
                let mut models = vec![
                    model("Opus", "claudeAgent", "claude-opus-5-5"),
                    model("Sol", "codex", "gpt-6.1-sol"),
                    model("Sonnet", "claudeAgent", "claude-sonnet-5-5"),
                ];
                // The local Qwen runs on the Mac (docs/chat.md).
                if cfg!(target_os = "macos") {
                    models.push(ChatModel {
                        lite_provider: Some("piLite".into()),
                        ..model("Qwen", "pi", "ollama/qwen3.8:27b-dflash2-nvfp4")
                    });
                }
                models
            },
            t3: T3Settings::default(),
        }
    }
}

impl Default for T3Settings {
    fn default() -> Self {
        Self {
            command: if cfg!(windows) {
                "~/.t3/bin/t3.cmd".into()
            } else {
                "~/.t3/bin/t3".into()
            },
            project: "~/Atrium/chats".into(),
            default_model: "Opus".into(),
        }
    }
}

impl ChatSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.hotkey.trim().is_empty() {
            return Err("chat.hotkey is empty".into());
        }
        if self.models.is_empty() {
            return Err("chat.models is empty".into());
        }
        for (i, m) in self.models.iter().enumerate() {
            if m.label.trim().is_empty()
                || m.provider.trim().is_empty()
                || m.model.trim().is_empty()
            {
                return Err(format!(
                    "chat.models[{i}] needs a label, provider and model"
                ));
            }
            if m.lite_provider
                .as_deref()
                .is_some_and(|p| p.trim().is_empty())
            {
                return Err(format!("chat.models[{i}].lite_provider is empty"));
            }
            if self.models[..i].iter().any(|o| o.label == m.label) {
                return Err(format!("chat.models: {:?} is listed twice", m.label));
            }
        }
        Ok(())
    }

    pub fn model(&self, label: &str) -> Option<&ChatModel> {
        self.models.iter().find(|m| m.label == label)
    }

    /// Whether `model` is T3's default here (`t3.default_model`) and runs
    /// on its own provider, so T3 can start it with its default options.
    pub fn is_t3_default(&self, model: &ChatModel, t3_tools: bool) -> bool {
        self.t3.default_model == model.label && model.provider_for(t3_tools) == model.provider
    }

    /// `default_model`, or the first model when it names none of them.
    pub fn default_label(&self) -> &str {
        self.model(&self.default_model)
            .or(self.models.first())
            .map_or("", |m| m.label.as_str())
    }
}

/// Where a chat goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    /// A new T3 thread on this Mac.
    T3,
    /// A Hermes thread on Discord (not set up yet).
    Hermes,
}

impl Surface {
    pub const ALL: [Surface; 2] = [Surface::T3, Surface::Hermes];

    pub fn label(self) -> &'static str {
        match self {
            Surface::T3 => "T3",
            Surface::Hermes => "Hermes (Discord)",
        }
    }

    pub fn available(self) -> bool {
        matches!(self, Surface::T3)
    }
}

/// What the popup sends on Submit.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatRequest {
    /// A `label` from the settings' models.
    pub model: String,
    pub surface: Surface,
    #[serde(default)]
    pub instructions: String,
    /// Keep T3's tools layer for a model that has a `lite_provider`.
    #[serde(default)]
    pub t3_tools: bool,
}

const NO_INSTRUCTIONS: &str = "Help me with the text I selected, below.";
const TITLE_CHARS: usize = 60;

/// The chat's first message: the instructions, then the captured text
/// marked up so the model can tell the selection from its surroundings.
pub fn first_message(capture: &CapturePayload, instructions: &str) -> String {
    let instructions = instructions.trim();
    let mut out = String::new();
    out.push_str(if instructions.is_empty() {
        NO_INSTRUCTIONS
    } else {
        instructions
    });
    let selection = capture.selection.trim();
    let from = [capture.app_name.as_deref(), capture.window_title.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if selection.is_empty() && from.is_empty() {
        return out;
    }
    out.push_str("\n\n<captured");
    if !from.is_empty() {
        out.push_str(&format!(" from=\"{}\"", attr(&from)));
    }
    if let Some(link) = capture.link() {
        out.push_str(&format!(" url=\"{}\"", attr(link)));
    }
    out.push_str(">\n");
    let mut part = |tag: &str, text: Option<&str>| {
        if let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) {
            out.push_str(&format!("<{tag}>\n{t}\n</{tag}>\n"));
        }
    };
    part("before", capture.context_before.as_deref());
    part("selection", Some(selection));
    part("after", capture.context_after.as_deref());
    out.push_str("</captured>");
    out
}

fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\n', " ")
}

/// The thread's title: the first line of the instructions, else of the
/// selection, shortened.
pub fn title(capture: &CapturePayload, instructions: &str) -> String {
    let first = |s: &str| {
        s.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
    };
    let line = first(instructions)
        .or_else(|| first(&capture.selection))
        .unwrap_or_else(|| "Chat".into());
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `path` with a leading `~/` (or a lone `~`) replaced by `home`.
pub fn expand_home(path: &str, home: &Path) -> String {
    match path.strip_prefix('~') {
        Some("") => home.display().to_string(),
        Some(rest) if rest.starts_with('/') => format!("{}{rest}", home.display()),
        _ => path.to_owned(),
    }
}

/// Arguments for `t3 thread start`, which reads the message from stdin.
pub fn t3_start_args(project: &str, model: &ChatModel, t3_tools: bool, title: &str) -> Vec<String> {
    [
        "thread",
        "start",
        project,
        "-",
        "--title",
        title,
        "--provider",
        model.provider_for(t3_tools),
        "--model",
        &model.model,
        "--json",
    ]
    .map(str::to_owned)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_core::capture::CaptureMethod;

    fn capture() -> CapturePayload {
        CapturePayload {
            selection: "Ship the release on Friday".into(),
            context_before: Some("Notes from standup.".into()),
            context_after: None,
            app_name: Some("Slack".into()),
            bundle_id: None,
            window_title: Some("#team \"core\"".into()),
            url: Some("https://x.test/c/1".into()),
            method: CaptureMethod::Accessibility,
            captured_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn first_message_marks_up_the_capture() {
        let m = first_message(&capture(), "  Draft a reply  ");
        assert_eq!(
            m,
            "Draft a reply\n\n<captured from=\"Slack · #team &quot;core&quot;\" url=\"https://x.test/c/1\">\n\
             <before>\nNotes from standup.\n</before>\n\
             <selection>\nShip the release on Friday\n</selection>\n</captured>"
        );
        assert!(first_message(&capture(), "").starts_with(NO_INSTRUCTIONS));
        let empty = CapturePayload {
            selection: String::new(),
            app_name: None,
            window_title: None,
            ..capture()
        };
        assert_eq!(first_message(&empty, "Plan my week"), "Plan my week");
    }

    #[test]
    fn title_prefers_instructions_and_is_short() {
        assert_eq!(title(&capture(), "\n Draft a reply\nmore"), "Draft a reply");
        assert_eq!(title(&capture(), ""), "Ship the release on Friday");
        let long = "x".repeat(100);
        let t = title(&capture(), &long);
        assert_eq!(t.chars().count(), TITLE_CHARS);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn defaults_validate_and_bad_models_fail() {
        let s = ChatSettings::default();
        s.validate().unwrap();
        assert_eq!(s.default_label(), "Opus");
        // The local Qwen is the Mac's.
        assert_eq!(
            s.model("Qwen").map(|m| m.provider.as_str()),
            cfg!(target_os = "macos").then_some("pi")
        );
        let other = ChatSettings {
            default_model: "Nope".into(),
            ..s.clone()
        };
        assert_eq!(other.default_label(), "Opus");
        let mut blank = s.clone();
        blank.models[0].lite_provider = Some(" ".into());
        assert!(blank.validate().is_err());
        let mut twice = s.clone();
        twice.models.push(twice.models[0].clone());
        assert!(twice.validate().is_err());
        let none = ChatSettings {
            models: vec![],
            ..s
        };
        assert!(none.validate().is_err());
    }

    #[test]
    fn expands_home_and_builds_t3_args() {
        let home = Path::new("/Users/me");
        assert_eq!(
            expand_home("~/Atrium/chats", home),
            "/Users/me/Atrium/chats"
        );
        assert_eq!(expand_home("~", home), "/Users/me");
        assert_eq!(expand_home("~other/x", home), "~other/x");
        assert_eq!(expand_home("/opt/t3", home), "/opt/t3");
        let s = ChatSettings::default();
        let args = t3_start_args("/p", s.model("Sol").unwrap(), false, "Hi");
        assert_eq!(
            args.join(" "),
            "thread start /p - --title Hi --provider codex --model gpt-6.1-sol --json"
        );
        let qwen = ChatModel {
            label: "Qwen".into(),
            provider: "pi".into(),
            model: "qwen".into(),
            lite_provider: Some("piLite".into()),
        };
        let provider = |t3_tools| t3_start_args("/p", &qwen, t3_tools, "Hi")[7].clone();
        assert_eq!(provider(false), "piLite");
        assert_eq!(provider(true), "pi");
    }

    #[test]
    fn surfaces() {
        assert!(Surface::T3.available());
        assert!(!Surface::Hermes.available());
        let r: ChatRequest =
            serde_json::from_str(r#"{"model":"Opus","surface":"hermes"}"#).unwrap();
        assert_eq!(r.surface, Surface::Hermes);
        assert_eq!(r.instructions, "");
        assert!(!r.t3_tools);
    }
}
