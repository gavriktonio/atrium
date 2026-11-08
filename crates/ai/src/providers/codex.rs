use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use lifehub_core::{Error, Result};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::util::{parse_json_answer, provider_err};
use crate::{JsonRequest, LlmProvider};

/// Runs jobs on the user's ChatGPT subscription through the official Codex
/// CLI (`codex exec --output-schema`), which must be logged in with
/// "Sign in with ChatGPT" for the user running the hub (ADR 0007).
///
/// Each call starts a short-lived, ephemeral, read-only Codex session in an
/// empty temporary directory, so the agent has nothing to read or change.
pub struct CodexCliProvider {
    bin: String,
    model: Option<String>,
    reasoning_effort: String,
    timeout: Duration,
}

impl CodexCliProvider {
    pub fn new(bin: Option<&str>, model: Option<&str>) -> Self {
        Self {
            bin: bin.unwrap_or("codex").to_string(),
            model: model.map(str::to_string),
            reasoning_effort: "low".into(),
            timeout: Duration::from_secs(180),
        }
    }

    /// Codex `model_reasoning_effort`, e.g. `none`, `low`, `medium`.
    pub fn with_reasoning_effort(mut self, effort: &str) -> Self {
        self.reasoning_effort = effort.to_string();
        self
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub(crate) fn prompt(req: &JsonRequest) -> String {
        format!(
            "{}\n\n---\n\n{}\n\n---\nAnswer with the JSON object only. Do not run commands, \
             read files or browse; everything you need is above.",
            req.system, req.user
        )
    }

    pub(crate) fn args(&self, dir: &std::path::Path) -> Vec<String> {
        let mut args: Vec<String> = [
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--ignore-user-config",
            "--ignore-rules",
            "--color",
            "never",
            "-s",
            "read-only",
        ]
        .map(String::from)
        .into();
        args.push("-C".into());
        args.push(dir.display().to_string());
        args.push("--output-schema".into());
        args.push(dir.join("schema.json").display().to_string());
        args.push("-o".into());
        args.push(dir.join("answer.json").display().to_string());
        args.push("-c".into());
        args.push(format!(
            "model_reasoning_effort=\"{}\"",
            self.reasoning_effort
        ));
        if let Some(model) = &self.model {
            args.push("-m".into());
            args.push(model.clone());
        }
        args.push("-".into());
        args
    }
}

#[async_trait]
impl LlmProvider for CodexCliProvider {
    fn name(&self) -> &str {
        "codex"
    }

    async fn available(&self) -> bool {
        let status = Command::new(&self.bin)
            .args(["login", "status"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        matches!(
            tokio::time::timeout(Duration::from_secs(10), status).await,
            Ok(Ok(s)) if s.success()
        )
    }

    async fn complete_json(&self, req: &JsonRequest) -> Result<Value> {
        let dir = tempfile::tempdir().map_err(|e| provider_err("codex", e))?;
        let schema = serde_json::to_vec(&req.schema).map_err(|e| provider_err("codex", e))?;
        tokio::fs::write(dir.path().join("schema.json"), schema)
            .await
            .map_err(|e| provider_err("codex", e))?;

        let mut child = Command::new(&self.bin)
            .args(self.args(dir.path()))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Unavailable(format!("codex: cannot start {}: {e}", self.bin)))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(Self::prompt(req).as_bytes())
            .await
            .map_err(|e| provider_err("codex", e))?;
        drop(stdin);

        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| Error::Unavailable(format!("codex: timed out after {:?}", self.timeout)))?
            .map_err(|e| provider_err("codex", e))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .lines()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(provider_err(
                "codex",
                format!("exit {}: {tail}", output.status),
            ));
        }
        let answer = tokio::fs::read_to_string(dir.path().join("answer.json"))
            .await
            .map_err(|e| provider_err("codex", format!("no answer file: {e}")))?;
        parse_json_answer("codex", &answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn args_are_ephemeral_and_read_only() {
        let p = CodexCliProvider::new(None, Some("gpt-6-luna"));
        let args = p.args(std::path::Path::new("/tmp/x"));
        let joined = args.join(" ");
        assert!(joined.contains("--ephemeral"));
        assert!(joined.contains("-s read-only"));
        assert!(joined.contains("--output-schema /tmp/x/schema.json"));
        assert!(joined.contains("-m gpt-6-luna"));
        assert_eq!(args.last().unwrap(), "-");
    }

    #[tokio::test]
    async fn missing_binary_is_unavailable() {
        let p = CodexCliProvider::new(Some("/nonexistent/codex"), None);
        assert!(!p.available().await);
        let req = JsonRequest::new("t/v1", "s", "u", json!({"type": "object"}));
        assert!(matches!(
            p.complete_json(&req).await,
            Err(Error::Unavailable(_))
        ));
    }
}
