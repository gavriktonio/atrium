//! `lifehub://` links, for Raycast, Shortcuts, Alfred, Stream Deck and the
//! browser:
//!
//! - `lifehub://capture`: capture the current selection, as the hotkey does.
//! - `lifehub://capture?text=…[&before=…&after=…&title=…&url=…&app=…]`:
//!   capture the given text.
//! - `lifehub://review`: open the next pending suggestion.

use lifehub_capture::{Frontmost, Selection};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// Read the selection from the frontmost app.
    CaptureSelection,
    /// Text handed over in the link.
    CaptureText(Frontmost, Selection),
    Review,
}

pub fn parse(link: &str) -> Result<Link, String> {
    let url = Url::parse(link).map_err(|e| format!("{link}: {e}"))?;
    if url.scheme() != "lifehub" {
        return Err(format!("{link}: not a lifehub:// link"));
    }
    // `lifehub://capture` puts the action in the host; accept a path too.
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
    match action {
        "capture" => match get("text") {
            None => Ok(Link::CaptureSelection),
            Some(text) => Ok(Link::CaptureText(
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
            )),
        },
        "review" => Ok(Link::Review),
        other => Err(format!("unknown lifehub:// action {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_capture_and_review_links() {
        assert_eq!(parse("lifehub://capture").unwrap(), Link::CaptureSelection);
        assert_eq!(
            parse("lifehub:///capture/").unwrap(),
            Link::CaptureSelection
        );
        assert_eq!(parse("lifehub://review").unwrap(), Link::Review);
        let Link::CaptureText(front, sel) = parse(
            "lifehub://capture?text=Fix%20the%20build&url=https%3A%2F%2Fx.test%2F1&app=Raycast&before=",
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
    fn rejects_other_links() {
        assert!(parse("https://capture").is_err());
        assert!(parse("lifehub://delete-everything").is_err());
        assert!(parse("not a url").is_err());
    }
}
