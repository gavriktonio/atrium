//! What the Mac edge app sends to the hub when the user captures text.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    /// Read through the macOS Accessibility API (selection + surrounding text).
    Accessibility,
    /// Simulated copy; selection only, no surrounding text.
    Clipboard,
    /// `lifehub://capture?...` from Raycast, Shortcuts, etc.
    UrlScheme,
    /// macOS Services / right-click menu.
    Service,
    /// Browser extension.
    Browser,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturePayload {
    pub selection: String,
    /// Text before the selection in the same element, nearest last.
    pub context_before: Option<String>,
    /// Text after the selection in the same element.
    pub context_after: Option<String>,
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
    pub window_title: Option<String>,
    /// Document or page URL when the app exposes one.
    pub url: Option<String>,
    pub method: CaptureMethod,
    pub captured_at: DateTime<Utc>,
}
