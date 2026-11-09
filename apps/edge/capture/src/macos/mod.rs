//! macOS backend: the Accessibility API for the selection and its context,
//! AppKit for app names and the clipboard, Core Graphics for ⌘C.
//!
//! Three ways to read a selection, tried in order (see [`strategies`]):
//! - `value`: text fields and editors expose `AXSelectedTextRange` and the
//!   whole text as `AXValue`; split it around the range.
//! - `markers`: web content (Safari, Chrome, Electron apps such as Notion
//!   and OpenWhispr) exposes `AXSelectedTextMarkerRange`; read the text from
//!   the document start to the selection and from the selection to the end.
//! - `selected-text`: `AXSelectedText` alone, without context.
//!
//! Electron and Chromium apps only build their accessibility tree once asked
//! to (`AXManualAccessibility` / `AXEnhancedUserInterface`), so the first
//! capture in such an app turns that on and waits briefly.

#![allow(unsafe_code)] // FFI to HIServices; each unsafe block says why it is sound.

pub mod ax;
mod ffi;
mod pasteboard;
pub mod probe;

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use core_foundation::base::CFType;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};

pub use ax::{Element, is_trusted};
pub use pasteboard::{GeneralPasteboard, KeyboardCopy};

use crate::text::split_utf16;
use crate::{Error, Frontmost, Platform, Result, Selection};

/// Longest one Accessibility call may block on a busy app, in seconds.
const AX_TIMEOUT: f32 = 0.5;
/// How much text to fetch on each side when an app cannot give the whole
/// value, in UTF-16 units. Trimmed to the real limits later.
const FETCH_AROUND: usize = 6_000;

/// Chromium-based browsers, which need `AXEnhancedUserInterface` for web
/// content. Electron apps use `AXManualAccessibility`, set for every app.
const CHROMIUM_BROWSERS: &[&str] = &[
    "com.google.Chrome",
    "com.google.Chrome.canary",
    "com.brave.Browser",
    "com.microsoft.edgemac",
    "company.thebrowser.Browser",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
];

pub struct MacPlatform {
    /// Apps (by pid) we already asked to build their accessibility tree.
    enabled: Mutex<HashSet<i32>>,
}

impl Default for MacPlatform {
    fn default() -> Self {
        Self::new()
    }
}

/// The frontmost app's element and pid: asked of the Accessibility API,
/// or of AppKit when that fails (it can return "cannot complete" right
/// after a focus change).
pub fn focused_app() -> Option<(Element, i32)> {
    let system = Element::system_wide();
    system.set_timeout(AX_TIMEOUT);
    let (app, pid) = match system.element("AXFocusedApplication") {
        Some(app) => {
            let pid = app.pid()?;
            (app, pid)
        }
        None => {
            let pid = NSWorkspace::sharedWorkspace()
                .frontmostApplication()?
                .processIdentifier();
            (Element::application(pid), pid)
        }
    };
    app.set_timeout(AX_TIMEOUT);
    Some((app, pid))
}

/// Name and bundle id of a running app.
pub fn app_identity(pid: i32) -> (Option<String>, Option<String>) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return (None, None);
    };
    (
        app.localizedName().map(|s| s.to_string()),
        app.bundleIdentifier().map(|s| s.to_string()),
    )
}

/// The nearest `AXWebArea` at or above `el`.
fn web_area(el: &Element) -> Option<Element> {
    let mut cur = Some(el.clone());
    for _ in 0..40 {
        let e = cur?;
        if e.role().as_deref() == Some("AXWebArea") {
            return Some(e);
        }
        cur = e.element("AXParent");
    }
    None
}

fn selection_by_value(el: &Element) -> Option<Selection> {
    let (loc, len) = el.range("AXSelectedTextRange")?;
    if len == 0 {
        return None;
    }
    if let Some(full) = el.string("AXValue")
        && let Some((before, sel, after)) = split_utf16(&full, loc, len)
    {
        return Some(Selection {
            text: sel.to_owned(),
            before: Some(before.to_owned()),
            after: Some(after.to_owned()),
        });
    }
    // No usable AXValue: ask for the text on each side by range.
    let text = el
        .attr("AXSelectedText")
        .ok()
        .and_then(|v| ax::to_string(&v))?;
    let string_for = |loc: usize, len: usize| {
        let range = ax::range_value(loc, len)?;
        el.param("AXStringForRange", &range)
            .ok()
            .and_then(|v| ax::to_string(&v))
    };
    let total = el
        .attr("AXNumberOfCharacters")
        .ok()
        .and_then(|v| v.downcast::<core_foundation::number::CFNumber>())
        .and_then(|n| n.to_i64())
        .map(|n| n.max(0) as usize);
    let start = loc.saturating_sub(FETCH_AROUND);
    let before = string_for(start, loc - start);
    let end = loc + len;
    let after = total.and_then(|t| {
        let n = t.saturating_sub(end).min(FETCH_AROUND);
        (n > 0).then(|| string_for(end, n)).flatten()
    });
    Some(Selection {
        text,
        before,
        after,
    })
}

fn selection_by_markers(el: &Element) -> Option<Selection> {
    let area = web_area(el);
    let holder = |name: &str| {
        el.attr(name)
            .ok()
            .or_else(|| area.as_ref().and_then(|a| a.attr(name).ok()))
    };
    let sel_range = holder("AXSelectedTextMarkerRange").filter(ax::markers::is_range)?;
    let reader = area.as_ref().unwrap_or(el);
    let text_of = |range: &CFType| {
        reader
            .param("AXStringForTextMarkerRange", range)
            .ok()
            .and_then(|v| ax::to_string(&v))
    };
    let text = text_of(&sel_range)?;
    if text.is_empty() {
        return None;
    }
    let doc_start = holder("AXStartTextMarker");
    let doc_end = holder("AXEndTextMarker");
    let sel_start = ax::markers::start(&sel_range);
    let sel_end = ax::markers::end(&sel_range);
    let between = |a: &Option<CFType>, b: &Option<CFType>| {
        let range = ax::markers::range(a.as_ref()?, b.as_ref()?)?;
        text_of(&range)
    };
    Some(Selection {
        text,
        before: between(&doc_start, &sel_start),
        after: between(&sel_end, &doc_end),
    })
}

fn selection_by_selected_text(el: &Element) -> Option<Selection> {
    let text = el.string("AXSelectedText").filter(|t| !t.is_empty())?;
    Some(Selection {
        text,
        before: None,
        after: None,
    })
}

type Strategy = (&'static str, fn(&Element) -> Option<Selection>);

/// Every way of reading a selection, best first, for the probe and for
/// [`MacPlatform::read_selection`].
pub fn strategies() -> &'static [Strategy] {
    &[
        ("value", selection_by_value),
        ("markers", selection_by_markers),
        ("selected-text", selection_by_selected_text),
    ]
}

impl MacPlatform {
    pub fn new() -> Self {
        Self {
            enabled: Mutex::new(HashSet::new()),
        }
    }

    /// Asks Electron and Chromium apps to build their accessibility tree.
    /// Returns true the first time for an app, when the caller should give
    /// it a moment before reading.
    pub fn enable_web_accessibility(&self, app: &Element, pid: i32) -> bool {
        let mut enabled = self.enabled.lock().expect("enabled lock");
        if !enabled.insert(pid) {
            return false;
        }
        let electron = app.set_bool("AXManualAccessibility", true) == ffi::AX_SUCCESS;
        let (_, bundle) = app_identity(pid);
        let chromium = bundle
            .as_deref()
            .is_some_and(|b| CHROMIUM_BROWSERS.contains(&b))
            && app.set_bool("AXEnhancedUserInterface", true) == ffi::AX_SUCCESS;
        tracing::debug!(pid, electron, chromium, "enabled web accessibility");
        electron || chromium
    }

    /// The focused element of the frontmost app, after enabling web
    /// accessibility where needed.
    pub fn focused_element(&self) -> Result<Option<(Element, i32)>> {
        if !is_trusted(false) {
            return Err(Error::NotTrusted);
        }
        let Some((app, pid)) = focused_app() else {
            return Ok(None);
        };
        if self.enable_web_accessibility(&app, pid) {
            std::thread::sleep(Duration::from_millis(250));
        }
        let el = app.element("AXFocusedUIElement");
        if let Some(el) = &el {
            el.set_timeout(AX_TIMEOUT);
        }
        Ok(el.map(|e| (e, pid)))
    }
}

impl Platform for MacPlatform {
    fn frontmost(&self) -> Frontmost {
        let Some((app, pid)) = focused_app() else {
            return Frontmost::default();
        };
        let (app_name, bundle_id) = app_identity(pid);
        let window = app.element("AXFocusedWindow");
        let window_title = window
            .as_ref()
            .and_then(|w| w.string("AXTitle"))
            .filter(|t| !t.is_empty());
        let web_url = app
            .element("AXFocusedUIElement")
            .and_then(|el| web_area(&el))
            .and_then(|a| a.string("AXURL"));
        let url = web_url
            .or_else(|| window.as_ref().and_then(|w| w.string("AXDocument")))
            .filter(|u| !u.is_empty());
        Frontmost {
            app_name,
            bundle_id,
            window_title,
            url,
        }
    }

    fn read_selection(&self) -> Result<Option<Selection>> {
        let Some((el, _)) = self.focused_element()? else {
            return Ok(None);
        };
        // Prefer a strategy that also found context.
        let mut first = None;
        for (name, read) in strategies() {
            if let Some(s) = read(&el).filter(|s| !s.text.trim().is_empty()) {
                let has_context = s.before.as_deref().is_some_and(|b| !b.trim().is_empty())
                    || s.after.as_deref().is_some_and(|a| !a.trim().is_empty());
                tracing::debug!(strategy = name, has_context, "selection read");
                if has_context {
                    return Ok(Some(s));
                }
                first.get_or_insert(s);
            }
        }
        Ok(first)
    }

    fn copy_selection(&self) -> Result<Option<String>> {
        crate::clipboard::copy_selection(
            &GeneralPasteboard,
            &KeyboardCopy,
            Duration::from_millis(400),
        )
    }
}
