//! Debug copies: the model's input for a capture as Markdown, to paste into
//! an analysis. The form's "Debug context" button copies the current
//! capture's; the test window's copy button copies every probe's.
//!
//! The hub renders the input (`POST /v1/debug/llm-input`) with the same code
//! it uses for guessing. When it is unreachable, the capture as the edge app
//! sends it is copied instead.

use std::fmt::Write as _;
use std::sync::Arc;

use lifehub_core::api::LlmInput;
use lifehub_core::capture::CapturePayload;
use tauri::{AppHandle, Manager};

use crate::flow::Edge;
use crate::probe::Reports;

const TABLE_HEAD: &str = "| App | Bundle id | Method | Selection | Before | After | URL | Notes |\n\
                          |---|---|---|---|---|---|---|---|";

async fn llm_input(edge: &Edge, capture: &CapturePayload) -> Result<LlmInput, String> {
    let client = edge
        .client
        .as_ref()
        .ok_or("no hub_url in edge.yaml, or no hub token")?;
    client.llm_input(capture).await.map_err(|e| e.to_string())
}

fn json_block(t: &mut String, value: &impl serde::Serialize) {
    let json = serde_json::to_string_pretty(value).unwrap_or_else(|e| e.to_string());
    let _ = writeln!(t, "```json\n{json}\n```\n");
}

fn shared_parts(t: &mut String, input: &LlmInput) {
    let _ = writeln!(t, "## System prompt\n\n{}\n", input.system.trim_end());
    let _ = writeln!(t, "## Answer schema");
    json_block(t, &input.schema);
}

fn unavailable(t: &mut String, why: &str, capture: &CapturePayload) {
    let _ = writeln!(
        t,
        "Model input not available: {why}. The capture as the edge app sends it:\n"
    );
    json_block(t, capture);
}

/// The current form's capture: model input, then the hub's suggestion.
#[tauri::command]
pub async fn debug_context(app: AppHandle) -> Result<String, String> {
    let edge = app.state::<Arc<Edge>>().inner().clone();
    let form = edge.form().ok_or("there is no capture")?;
    let mut t = String::from("# lifehub capture\n\n");
    match llm_input(&edge, &form.capture).await {
        Ok(input) => {
            let _ = writeln!(
                t,
                "Template `{}`\n\n## User prompt\n\n{}\n",
                input.template,
                input.user.trim_end()
            );
            shared_parts(&mut t, &input);
        }
        Err(why) => unavailable(&mut t, &why, &form.capture),
    }
    let _ = writeln!(t, "## Suggestion\n\nPhase `{:?}`", form.phase);
    if let Some(note) = &form.note {
        let _ = writeln!(t, "Note: {note}");
    }
    t.push('\n');
    match &form.suggestion {
        Some(s) => json_block(&mut t, s),
        None => t.push_str("None yet.\n"),
    }
    Ok(t)
}

/// Every probe of this session: the results rows, each capture's user
/// prompt, and the system prompt and schema once (they do not depend on the
/// capture).
#[tauri::command]
pub async fn copy_probes(app: AppHandle) -> Result<String, String> {
    let edge = app.state::<Arc<Edge>>().inner().clone();
    let reports = app.state::<Reports>().list();
    let mut t = format!("# lifehub capture probe\n\n{TABLE_HEAD}\n");
    for r in reports.iter().filter(|r| !r.row.is_empty()) {
        let _ = writeln!(t, "{}", r.row);
    }
    t.push('\n');
    let mut shared = None;
    for (i, r) in reports.iter().enumerate() {
        let _ = writeln!(t, "## {}. {}\n", i + 1, r.app);
        let Some(capture) = &r.payload else {
            let _ = writeln!(t, "Nothing captured.\n");
            continue;
        };
        match llm_input(&edge, capture).await {
            Ok(input) => {
                let _ = writeln!(t, "{}\n", input.user.trim_end());
                shared.get_or_insert(input);
            }
            Err(why) => unavailable(&mut t, &why, capture),
        }
    }
    if let Some(input) = shared {
        let _ = writeln!(t, "# The same for every capture (`{}`)\n", input.template);
        shared_parts(&mut t, &input);
    }
    Ok(t)
}
