//! `atrium://` links, for Raycast, Shortcuts, Alfred, Stream Deck and the
//! browser:
//!
//! - `atrium://capture`: capture the current selection, as the hotkey does.
//! - `atrium://capture?text=…[&before=…&after=…&title=…&url=…&app=…]`:
//!   capture the given text.
//! - `atrium://chat`, `atrium://chat?text=…` (same parameters as
//!   capture): start a chat about the selection or the given text.
//! - `atrium://review`: open the next pending suggestion.
//! - `atrium://open`: open the dashboard.
//! - `atrium://open?screen=today`, `atrium://open?task=<ref>`: open it on a
//!   screen, or on a task (the Today widget's taps).
//! - `atrium://pair?hub=…&token=…`: connect this device to a hub, from the
//!   QR code `atrium-hub token create --qr` prints.

use atrium_capture::{Frontmost, Selection};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// Read the selection from the frontmost app.
    CaptureSelection,
    /// Text handed over in the link.
    CaptureText(Frontmost, Selection),
    /// Start a chat about the frontmost app's selection.
    ChatSelection,
    /// Start a chat about text handed over in the link.
    ChatText(Frontmost, Selection),
    Review,
    Open,
    /// Open the dashboard on a route (`today`, `task/<ref>`).
    OpenAt(String),
    Pair {
        hub: String,
        token: String,
    },
}

pub fn parse(link: &str) -> Result<Link, String> {
    let url = Url::parse(link).map_err(|e| format!("{link}: {e}"))?;
    if url.scheme() != "atrium" {
        return Err(format!("{link}: not a atrium:// link"));
    }
    // `atrium://capture` puts the action in the host; accept a path too.
    let action = url
        .host_str()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| url.path().trim_matches('/'));
    let get = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
    };
    let text = || {
        get("text").map(|text| {
            (
                Frontmost {
                    app_name: get("app"),
                    bundle_id: None,
                    window_title: get("title"),
                    url: get("url"),
                },
                Selection {
                    text,
                    before: get("before"),
                    after: get("after"),
                },
            )
        })
    };
    match action {
        "capture" => Ok(match text() {
            None => Link::CaptureSelection,
            Some((front, sel)) => Link::CaptureText(front, sel),
        }),
        "chat" => Ok(match text() {
            None => Link::ChatSelection,
            Some((front, sel)) => Link::ChatText(front, sel),
        }),
        "review" => Ok(Link::Review),
        "open" => Ok(match (get("task"), get("screen")) {
            (Some(task), _) => {
                let encoded: String =
                    url::form_urlencoded::byte_serialize(task.as_bytes()).collect();
                Link::OpenAt(format!("task/{encoded}"))
            }
            (None, Some(s)) if s.bytes().all(|b| b.is_ascii_lowercase()) => Link::OpenAt(s),
            _ => Link::Open,
        }),
        "pair" => {
            let hub = get("hub").ok_or("the pairing link has no hub")?;
            let token = get("token").ok_or("the pairing link has no token")?;
            let parsed = Url::parse(&hub).map_err(|e| format!("hub {hub:?}: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(format!("hub {hub:?} is not an http(s) address"));
            }
            Ok(Link::Pair {
                hub: hub.trim_end_matches('/').to_owned(),
                token,
            })
        }
        other => Err(format!("unknown atrium:// action {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_capture_and_review_links() {
        assert_eq!(parse("atrium://capture").unwrap(), Link::CaptureSelection);
        assert_eq!(parse("atrium:///capture/").unwrap(), Link::CaptureSelection);
        assert_eq!(parse("atrium://review").unwrap(), Link::Review);
        let Link::CaptureText(front, sel) = parse(
            "atrium://capture?text=Fix%20the%20build&url=https%3A%2F%2Fx.test%2F1&app=Raycast&before=",
        )
        .unwrap() else {
            panic!("expected text");
        };
        assert_eq!(sel.text, "Fix the build");
        assert_eq!(sel.before, None);
        assert_eq!(front.url.as_deref(), Some("https://x.test/1"));
        assert_eq!(front.app_name.as_deref(), Some("Raycast"));
    }

    #[test]
    fn parses_chat_links() {
        assert_eq!(parse("atrium://chat").unwrap(), Link::ChatSelection);
        let Link::ChatText(front, sel) =
            parse("atrium://chat?text=Plan%20this&title=Mail").unwrap()
        else {
            panic!("expected text");
        };
        assert_eq!(sel.text, "Plan this");
        assert_eq!(front.window_title.as_deref(), Some("Mail"));
    }

    #[test]
    fn parses_pairing_links() {
        assert_eq!(
            parse("atrium://pair?hub=http%3A%2F%2Fhermes-live%3A7410%2F&token=abc").unwrap(),
            Link::Pair {
                hub: "http://hermes-live:7410".into(),
                token: "abc".into()
            }
        );
        assert_eq!(parse("atrium://open").unwrap(), Link::Open);
        assert_eq!(
            parse("atrium://open?screen=today").unwrap(),
            Link::OpenAt("today".into())
        );
        assert_eq!(
            parse("atrium://open?task=notion%3Awork%3Ad1%3Apage").unwrap(),
            Link::OpenAt("task/notion%3Awork%3Ad1%3Apage".into())
        );
        assert_eq!(parse("atrium://open?screen=..%2Fx").unwrap(), Link::Open);
        assert!(parse("atrium://pair?hub=http%3A%2F%2Fh").is_err());
        assert!(parse("atrium://pair?hub=file%3A%2F%2F%2Fetc&token=t").is_err());
    }

    #[test]
    fn rejects_other_links() {
        assert!(parse("https://capture").is_err());
        assert!(parse("atrium://delete-everything").is_err());
        assert!(parse("not a url").is_err());
    }
}
