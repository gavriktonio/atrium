//! Reads what the user selected, the text around it and where it came from
//! (app, window, URL), and turns it into a [`CapturePayload`] for the hub.
//!
//! The OS-specific part is the [`Platform`] trait: one implementation per
//! OS ([`macos`] uses the Accessibility API; Windows will use UI
//! Automation). Everything else is shared: the fallback order
//! ([`capture`]), trimming the context ([`text`]) and the clipboard fallback
//! ([`clipboard`]), so a new backend only answers "what is selected and
//! what is around it".

pub mod clipboard;
pub mod text;

#[cfg(target_os = "macos")]
pub mod macos;

use chrono::Utc;
use lifehub_core::capture::{CaptureMethod, CapturePayload};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The app may not read other apps (macOS: Accessibility permission).
    #[error("lifehub is not allowed to read other apps; grant it Accessibility access")]
    NotTrusted,
    #[error("{0}")]
    Platform(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The frontmost app and its focused window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frontmost {
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
    pub window_title: Option<String>,
    /// Document or page URL, when the app exposes one.
    pub url: Option<String>,
}

/// What a backend read from the focused element. `before` and `after` are
/// untrimmed; [`capture`] cuts them to the [`Limits`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub text: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Selection {
    /// A selection that starts or ends inside a word (a drag that missed by
    /// a few characters) grows to the whole word, and the text around it
    /// loses the part it gained.
    pub fn widened(mut self) -> Self {
        if let Some(before) = &mut self.before {
            let n = text::cut_word_end(before, &self.text).len();
            if n > 0 {
                let fragment = before.split_off(before.len() - n);
                self.text.insert_str(0, &fragment);
            }
        }
        if let Some(after) = &mut self.after {
            let n = text::cut_word_start(&self.text, after).len();
            if n > 0 {
                let rest = after.split_off(n);
                self.text.push_str(after);
                *after = rest;
            }
        }
        self
    }
}

/// One OS's way of reading other apps.
pub trait Platform: Send + Sync {
    /// The frontmost app and window. Never fails; unknown fields stay `None`.
    fn frontmost(&self) -> Frontmost;
    /// Selection and surrounding text through the OS accessibility API.
    /// `Ok(None)` when nothing is selected or the app does not expose it.
    fn read_selection(&self) -> Result<Option<Selection>>;
    /// Selection only, by simulating the copy shortcut (the clipboard is
    /// restored afterwards). `Ok(None)` when nothing was copied.
    fn copy_selection(&self) -> Result<Option<String>>;
}

/// How much text to keep, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub selection: usize,
    pub before: usize,
    pub after: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            selection: 10_000,
            before: 1_500,
            after: 1_500,
        }
    }
}

/// Reads the selection with the accessibility API, falls back to the
/// clipboard, and returns an empty manual capture when both find nothing.
/// Errors from the backends are logged, not returned: the user still gets a
/// form to fill in by hand.
pub fn capture(platform: &dyn Platform, limits: &Limits) -> CapturePayload {
    let front = platform.frontmost();
    let mut method = CaptureMethod::Manual;
    let mut sel = Selection::default();
    match platform.read_selection() {
        Ok(Some(s)) if !s.text.trim().is_empty() => {
            method = CaptureMethod::Accessibility;
            sel = s;
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "accessibility capture failed"),
    }
    if method == CaptureMethod::Manual {
        match platform.copy_selection() {
            Ok(Some(text)) if !text.trim().is_empty() => {
                method = CaptureMethod::Clipboard;
                sel.text = text;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "clipboard capture failed"),
        }
    }
    payload(front, sel, method, limits)
}

/// Builds the payload from parts read elsewhere (e.g. a `lifehub://` link).
pub fn payload(
    front: Frontmost,
    sel: Selection,
    method: CaptureMethod,
    limits: &Limits,
) -> CapturePayload {
    let nonempty = |s: String| (!s.is_empty()).then_some(s);
    let sel = sel.widened();
    CapturePayload {
        selection: text::truncate(sel.text.trim(), limits.selection),
        context_before: sel
            .before
            .map(|b| text::trim_before(&b, limits.before))
            .and_then(nonempty),
        context_after: sel
            .after
            .map(|a| text::trim_after(&a, limits.after))
            .and_then(nonempty),
        app_name: front.app_name,
        bundle_id: front.bundle_id,
        window_title: front.window_title,
        url: front.url,
        method,
        captured_at: Utc::now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        ax: Result<Option<Selection>>,
        copy: Option<String>,
    }

    impl Platform for Fake {
        fn frontmost(&self) -> Frontmost {
            Frontmost {
                app_name: Some("Notes".into()),
                ..Frontmost::default()
            }
        }
        fn read_selection(&self) -> Result<Option<Selection>> {
            match &self.ax {
                Ok(s) => Ok(s.clone()),
                Err(_) => Err(Error::NotTrusted),
            }
        }
        fn copy_selection(&self) -> Result<Option<String>> {
            Ok(self.copy.clone())
        }
    }

    #[test]
    fn accessibility_first_then_clipboard_then_manual() {
        let limits = Limits::default();
        let ax = Fake {
            ax: Ok(Some(Selection {
                text: " do the thing ".into(),
                before: Some("before".into()),
                after: Some(String::new()),
            })),
            copy: Some("copied".into()),
        };
        let p = capture(&ax, &limits);
        assert_eq!(p.method, CaptureMethod::Accessibility);
        assert_eq!(p.selection, "do the thing");
        assert_eq!(p.context_before.as_deref(), Some("before"));
        assert_eq!(p.context_after, None);
        assert_eq!(p.app_name.as_deref(), Some("Notes"));

        let clip = Fake {
            ax: Err(Error::NotTrusted),
            copy: Some("copied".into()),
        };
        let p = capture(&clip, &limits);
        assert_eq!(p.method, CaptureMethod::Clipboard);
        assert_eq!(p.selection, "copied");
        assert_eq!(p.context_before, None);

        let blank = Fake {
            ax: Ok(Some(Selection::default())),
            copy: None,
        };
        let p = capture(&blank, &limits);
        assert_eq!(p.method, CaptureMethod::Manual);
        assert_eq!(p.selection, "");
    }

    #[test]
    fn a_selection_cut_mid_word_is_widened() {
        let s = Selection {
            text: "d document it as a priori".into(),
            before: Some("Investigate the issue an".into()),
            after: Some("ty — Anton".into()),
        }
        .widened();
        assert_eq!(s.text, "and document it as a priority");
        assert_eq!(s.before.as_deref(), Some("Investigate the issue "));
        assert_eq!(s.after.as_deref(), Some(" — Anton"));

        let whole = Selection {
            text: "a priority".into(),
            before: Some("as ".into()),
            after: None,
        };
        assert_eq!(whole.clone().widened(), whole);
    }
}
