//! What the edge app (Mac, later Windows) sends to the hub when the user
//! captures text.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    /// Read through the OS accessibility API (AX on macOS, UI Automation on
    /// Windows): selection + surrounding text.
    Accessibility,
    /// Simulated copy; selection only, no surrounding text.
    Clipboard,
    /// `atrium://capture?...` from Raycast, Shortcuts, etc.
    UrlScheme,
    /// macOS Services / right-click menu.
    Service,
    /// Browser extension.
    Browser,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

impl CapturePayload {
    /// `url`, unless it points inside an app bundle (an Electron app's own
    /// `file:///Applications/X.app/Contents/...` page), which says nothing
    /// about what was captured and is no use as a link.
    pub fn link(&self) -> Option<&str> {
        let url = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())?;
        let in_bundle = url
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("file://"))
            && url.contains(".app/Contents/");
        (!in_bundle).then_some(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_url(url: Option<&str>) -> CapturePayload {
        CapturePayload {
            selection: "x".into(),
            context_before: None,
            context_after: None,
            app_name: None,
            bundle_id: None,
            window_title: None,
            url: url.map(String::from),
            method: CaptureMethod::Accessibility,
            captured_at: DateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn link_skips_app_bundle_pages() {
        let bundle = "file:///Applications/OpenWhispr.app/Contents/Resources/app.asar/src/dist/index.html?panel=true";
        assert_eq!(with_url(Some(bundle)).link(), None);
        assert_eq!(with_url(Some("  ")).link(), None);
        assert_eq!(with_url(None).link(), None);
        assert_eq!(
            with_url(Some("https://example.com/a")).link(),
            Some("https://example.com/a")
        );
        assert_eq!(
            with_url(Some("file:///Users/me/notes.pdf")).link(),
            Some("file:///Users/me/notes.pdf")
        );
    }
}
