//! Step 1: signals that mark bulk mail, without a model. Each rule is
//! meant to be nearly always right; anything doubtful is left to the
//! scorer and the models. Mail Apple marks urgent or high-impact is never
//! skipped here.

use super::{Email, Leaf};

/// Senders that never read replies.
const NO_REPLY: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "mailer-daemon",
    "notifications",
    "notification",
    "bounce",
];

/// Subjects of calendar replies.
const CALENDAR_REPLIES: &[&str] = &[
    "accepted:",
    "declined:",
    "tentative:",
    "tentatively accepted:",
    "updated invitation:",
    "canceled event:",
    "cancelled event:",
    "invitation:",
];

fn header<'a>(e: &'a Email, name: &str) -> Option<&'a str> {
    e.headers.get(name).map(String::as_str)
}

fn no_reply_sender(e: &Email) -> bool {
    e.from.as_ref().is_some_and(|f| {
        let local = f.email.split('@').next().unwrap_or_default();
        NO_REPLY.iter().any(|n| local.contains(n))
    })
}

/// The label and reason when a rule says the email needs nothing.
pub fn prefilter(e: &Email) -> Option<(Leaf, &'static str)> {
    if let Some(a) = &e.apple
        && (a.urgent || a.high_impact)
    {
        return None;
    }
    let has = |l: &str| e.labels.iter().any(|x| x == l);
    if has("SPAM") {
        return Some((Leaf::Spam, "in the spam folder"));
    }
    if has("CATEGORY_PROMOTIONS") {
        return Some((Leaf::Promotion, "Gmail's Promotions tab"));
    }
    if has("CATEGORY_SOCIAL") {
        return Some((Leaf::Notification, "Gmail's Social tab"));
    }
    if let Some(c) = e.apple.as_ref().and_then(|a| a.category) {
        match c {
            1 => return Some((Leaf::Receipt, "Apple Mail's Transactions")),
            2 => return Some((Leaf::Notification, "Apple Mail's Updates")),
            3 => return Some((Leaf::Promotion, "Apple Mail's Promotions")),
            _ => {}
        }
    }
    if let Some(p) = header(e, "precedence").map(|p| p.trim().to_ascii_lowercase()) {
        match p.as_str() {
            "junk" => return Some((Leaf::Spam, "marked as junk by the sender")),
            "bulk" | "list" => return Some((Leaf::Newsletter, "bulk or list mail")),
            _ => {}
        }
    }
    if let Some(a) = header(e, "auto-submitted")
        && !a.trim().eq_ignore_ascii_case("no")
    {
        return Some((Leaf::Notification, "an automatic message"));
    }
    // One-click unsubscribe (RFC 8058) is what bulk senders use.
    if header(e, "list-unsubscribe-post").is_some() {
        return Some((Leaf::Newsletter, "a mailing with one-click unsubscribe"));
    }
    if header(e, "list-unsubscribe").is_some() && no_reply_sender(e) {
        return Some((Leaf::Notification, "a mailing from a no-reply address"));
    }
    let subject = e.subject.trim().to_lowercase();
    if CALENDAR_REPLIES.iter().any(|p| subject.starts_with(p))
        && !subject.starts_with("invitation:")
    {
        return Some((Leaf::CalendarEcho, "a reply to a calendar invitation"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::{Address, AppleCategory};

    fn email() -> Email {
        Email {
            from: Some(Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            }),
            subject: "Draft for Friday".into(),
            body: "Can you send the draft?".into(),
            labels: vec!["INBOX".into()],
            ..Default::default()
        }
    }

    #[test]
    fn a_personal_email_passes() {
        assert_eq!(prefilter(&email()), None);
        let mut e = email();
        e.headers
            .insert("list-unsubscribe".into(), "<mailto:u@x>".into());
        assert_eq!(prefilter(&e), None, "a list header alone is not enough");
    }

    #[test]
    fn bulk_signals_skip() {
        let with = |f: &dyn Fn(&mut Email)| {
            let mut e = email();
            f(&mut e);
            prefilter(&e).map(|(l, _)| l)
        };
        assert_eq!(
            with(&|e| e.labels.push("CATEGORY_PROMOTIONS".into())),
            Some(Leaf::Promotion)
        );
        assert_eq!(with(&|e| e.labels.push("SPAM".into())), Some(Leaf::Spam));
        assert_eq!(
            with(&|e| {
                e.headers.insert("precedence".into(), "Bulk".into());
            }),
            Some(Leaf::Newsletter)
        );
        assert_eq!(
            with(&|e| {
                e.headers
                    .insert("auto-submitted".into(), "auto-generated".into());
            }),
            Some(Leaf::Notification)
        );
        assert_eq!(
            with(&|e| {
                e.headers.insert("auto-submitted".into(), "no".into());
            }),
            None
        );
        assert_eq!(
            with(&|e| {
                e.headers.insert(
                    "list-unsubscribe-post".into(),
                    "List-Unsubscribe=One-Click".into(),
                );
            }),
            Some(Leaf::Newsletter)
        );
        assert_eq!(
            with(&|e| {
                e.headers
                    .insert("list-unsubscribe".into(), "<mailto:u@x>".into());
                e.from.as_mut().unwrap().email = "no-reply@service.example".into();
            }),
            Some(Leaf::Notification)
        );
        assert_eq!(
            with(&|e| e.subject = "Accepted: Sync on Friday".into()),
            Some(Leaf::CalendarEcho)
        );
        assert_eq!(
            with(&|e| e.subject = "Invitation: Sync on Friday".into()),
            None
        );
    }

    #[test]
    fn apples_categories_skip_unless_urgent() {
        let mut e = email();
        e.apple = Some(AppleCategory {
            category: Some(3),
            ..Default::default()
        });
        assert_eq!(prefilter(&e).map(|(l, _)| l), Some(Leaf::Promotion));
        e.apple.as_mut().unwrap().category = Some(0);
        assert_eq!(prefilter(&e), None, "Primary goes on");
        e.apple = Some(AppleCategory {
            category: Some(2),
            urgent: true,
            high_impact: false,
        });
        e.labels.push("CATEGORY_PROMOTIONS".into());
        assert_eq!(
            prefilter(&e),
            None,
            "urgent mail is never skipped by a rule"
        );
    }
}
