//! What can capture read in the app in front? Used by the menu bar app's
//! "Test capture…" item and the `probe` binary (docs/capture-probe.md).

use std::fmt::Write as _;
use std::time::Instant;

use lifehub_core::capture::{CaptureMethod, CapturePayload};

use super::{Element, MacPlatform, ax, is_trusted, strategies, web_area};
use crate::{Limits, Platform, Selection, capture, payload};

#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeOptions {
    /// List every attribute the focused element supports.
    pub attributes: bool,
    /// Also try the ⌘C fallback (briefly uses the clipboard).
    pub clipboard: bool,
    /// Dump the accessibility elements around where the selection starts
    /// (web content only), to see which ones add text that is not visible.
    pub tree: bool,
    /// How much the edge app keeps, for the payload.
    pub limits: Limits,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    /// App name, for headings.
    pub app: String,
    /// The full readable report. Contains short previews of the selection.
    pub text: String,
    /// One row for the results table in docs/capture-probe.md: counts only,
    /// no content.
    pub row: String,
    /// What the edge app would send to the hub. `None` without the
    /// Accessibility permission.
    pub payload: Option<CapturePayload>,
}

/// `"abc…xyz (123 chars)"`, on one line.
pub fn preview(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { '⏎' } else { c })
        .collect();
    let n = flat.chars().count();
    let shown = if n <= 100 {
        flat
    } else {
        let head: String = flat.chars().take(48).collect();
        let tail: String = flat.chars().skip(n - 48).collect();
        format!("{head} … {tail}")
    };
    format!("{shown:?} ({n} chars)")
}

/// How far above the element holding the selection start the dump begins,
/// and how much of the tree it shows.
const TREE_UP: usize = 3;
const TREE_DEPTH: usize = 6;
const TREE_NODES: usize = 80;

fn dump_tree(el: &Element, t: &mut String) {
    let area = web_area(el);
    let sel = el
        .attr("AXSelectedTextMarkerRange")
        .ok()
        .or_else(|| area.as_ref()?.attr("AXSelectedTextMarkerRange").ok())
        .filter(ax::markers::is_range);
    let leaf = sel.as_ref().and_then(ax::markers::start).and_then(|m| {
        el.element_for("AXUIElementForTextMarker", &m)
            .or_else(|| area.as_ref()?.element_for("AXUIElementForTextMarker", &m))
    });
    let Some(leaf) = leaf else {
        let _ = writeln!(t, "tree: no text-marker selection to start from");
        return;
    };
    let top = leaf
        .clone()
        .ancestors(TREE_UP + 1)
        .pop()
        .unwrap_or_else(|| leaf.clone());
    let _ = writeln!(
        t,
        "tree around the selection start (role subrole | description | title | value):"
    );
    let mut shown = 0;
    let mut stack = vec![(top, 0usize)];
    while let Some((e, depth)) = stack.pop() {
        if shown == TREE_NODES {
            let _ = writeln!(t, "  … more");
            break;
        }
        shown += 1;
        let attr = |name: &str| e.string(name).map_or("—".into(), |v| preview(&v));
        let here = if e == leaf {
            "   ← selection starts here"
        } else {
            ""
        };
        let _ = writeln!(
            t,
            "  {}{} {} | {} | {} | {}{here}",
            "  ".repeat(depth),
            e.role().unwrap_or_else(|| "?".into()),
            e.string("AXSubrole").unwrap_or_default(),
            attr("AXDescription"),
            attr("AXTitle"),
            attr("AXValue"),
        );
        if depth < TREE_DEPTH {
            for c in e.children().into_iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }
}

fn has_context(s: &Selection) -> bool {
    s.before.as_deref().is_some_and(|b| !b.trim().is_empty())
        || s.after.as_deref().is_some_and(|a| !a.trim().is_empty())
}

pub fn run(platform: &MacPlatform, o: ProbeOptions) -> Report {
    let mut t = String::new();
    if !is_trusted(false) {
        return Report {
            app: "?".into(),
            text: "Accessibility permission is missing: allow lifehub in System Settings → \
                   Privacy & Security → Accessibility."
                .into(),
            row: String::new(),
            payload: None,
        };
    }
    let started = Instant::now();
    let front = platform.frontmost();
    let app = front.app_name.clone().unwrap_or_else(|| "?".into());
    let _ = writeln!(
        t,
        "app       {app} ({})",
        front.bundle_id.as_deref().unwrap_or("?")
    );
    let _ = writeln!(
        t,
        "window    {:?}",
        front.window_title.as_deref().unwrap_or("")
    );
    let _ = writeln!(t, "url       {}", front.url.as_deref().unwrap_or("—"));
    let _ = writeln!(t, "          read in {} ms", started.elapsed().as_millis());

    let mut best: Option<(&str, Selection)> = None;
    let mut role = String::from("—");
    match platform.focused_element() {
        Ok(Some((el, _))) => {
            role = el.role().unwrap_or_else(|| "?".into());
            let _ = writeln!(
                t,
                "element   {role} {}",
                el.string("AXSubrole").unwrap_or_default()
            );
            let chain: Vec<String> = el
                .clone()
                .ancestors(12)
                .iter()
                .skip(1)
                .map(|e| e.role().unwrap_or_else(|| "?".into()))
                .collect();
            let _ = writeln!(t, "ancestors {}", chain.join(" > "));
            if o.attributes {
                let _ = writeln!(t, "attributes:\n  {}", el.attribute_names().join("\n  "));
                let _ = writeln!(
                    t,
                    "parameterized attributes:\n  {}",
                    el.parameterized_attribute_names().join("\n  ")
                );
            }
            let _ = writeln!(t);
            for (name, read) in strategies() {
                let started = Instant::now();
                let got = read(&el);
                let ms = started.elapsed().as_millis();
                match &got {
                    Some(s) => {
                        let _ = writeln!(t, "[{name}] {ms} ms");
                        let _ = writeln!(t, "  selection {}", preview(&s.text));
                        let _ = writeln!(
                            t,
                            "  before    {}",
                            s.before.as_deref().map_or("—".into(), preview)
                        );
                        let _ = writeln!(
                            t,
                            "  after     {}",
                            s.after.as_deref().map_or("—".into(), preview)
                        );
                    }
                    None => {
                        let _ = writeln!(t, "[{name}] {ms} ms: nothing");
                    }
                }
                if let Some(s) = got.filter(|s| !s.text.trim().is_empty()) {
                    let better = match &best {
                        None => true,
                        Some((_, b)) => has_context(&s) && !has_context(b),
                    };
                    if better {
                        best = Some((name, s));
                    }
                }
            }
            if o.tree {
                let _ = writeln!(t);
                dump_tree(&el, &mut t);
            }
        }
        Ok(None) => {
            let _ = writeln!(t, "no focused element: the app exposes nothing here");
        }
        Err(e) => {
            let _ = writeln!(t, "error: {e}");
        }
    }

    let mut copied: Option<usize> = None;
    let mut sent = None;
    if o.clipboard && best.is_none() {
        let started = Instant::now();
        match platform.copy_selection() {
            Ok(Some(text)) => {
                copied = Some(text.chars().count());
                let _ = writeln!(
                    t,
                    "[clipboard] {} ms\n  selection {}",
                    started.elapsed().as_millis(),
                    preview(&text)
                );
                // capture() would copy a second time; build its payload here.
                let sel = Selection {
                    text,
                    ..Selection::default()
                };
                sent = Some(payload(
                    front.clone(),
                    sel,
                    CaptureMethod::Clipboard,
                    &o.limits,
                ));
            }
            Ok(None) => {
                let _ = writeln!(t, "[clipboard] nothing copied");
            }
            Err(e) => {
                let _ = writeln!(t, "[clipboard] error: {e}");
            }
        }
    }

    if !o.clipboard || best.is_some() {
        let p = capture(platform, &o.limits);
        let _ = writeln!(
            t,
            "\nwhat the edge app would send: method {:?}, selection {} | before {} | after {} chars",
            p.method,
            p.selection.chars().count(),
            p.context_before.as_deref().map_or(0, |s| s.chars().count()),
            p.context_after.as_deref().map_or(0, |s| s.chars().count()),
        );
        sent = Some(p);
    }
    let sent = sent.unwrap_or_else(|| {
        payload(
            front.clone(),
            Selection::default(),
            CaptureMethod::Manual,
            &o.limits,
        )
    });

    let len = |s: Option<&str>| s.map_or(0, |s| s.chars().count());
    let sel = best.as_ref().map(|(_, s)| s);
    let method = match (&best, copied) {
        (Some((name, _)), _) => (*name).to_owned(),
        (None, Some(_)) => "clipboard".to_owned(),
        (None, None) => "none".to_owned(),
    };
    let row = format!(
        "| {app} | {} | {method} | {} | {} | {} | {} | role {role} |",
        front.bundle_id.as_deref().unwrap_or("?"),
        copied.unwrap_or_else(|| len(sel.map(|s| s.text.as_str()))),
        len(sel.and_then(|s| s.before.as_deref())),
        len(sel.and_then(|s| s.after.as_deref())),
        if front.url.is_some() { "yes" } else { "no" },
    );
    let _ = writeln!(t, "\nresults row:\n{row}");
    Report {
        app,
        text: t,
        row,
        payload: Some(sent),
    }
}
