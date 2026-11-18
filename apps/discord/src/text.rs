//! Message text: what the agent reads from Discord, and replies cut to
//! Discord's 2000-character limit.

/// Discord's limit for one message.
pub const LIMIT: usize = 2000;

/// Takes the bot's own mention out and writes other user mentions as
/// `@name`, so the agent reads names instead of ids.
pub fn clean(content: &str, bot_id: u64, mentions: &[(u64, String)]) -> String {
    let mut text = content
        .replace(&format!("<@{bot_id}>"), "")
        .replace(&format!("<@!{bot_id}>"), "");
    for (id, name) in mentions {
        if *id == bot_id {
            continue;
        }
        text = text
            .replace(&format!("<@{id}>"), &format!("@{name}"))
            .replace(&format!("<@!{id}>"), &format!("@{name}"));
    }
    text.trim().to_owned()
}

/// A thread's name from the message that started it.
pub fn thread_name(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let name: String = line.trim().chars().take(80).collect();
    if name.is_empty() {
        "Atrium".into()
    } else if line.trim().chars().count() > 80 {
        format!("{name}…")
    } else {
        name
    }
}

/// Splits a reply into messages of at most [`LIMIT`] characters, at line
/// breaks where it can, keeping code blocks closed in every part.
pub fn split(reply: &str) -> Vec<String> {
    let reply = reply.trim();
    if reply.is_empty() {
        return vec![];
    }
    // Room to close and reopen a code fence.
    let max = LIMIT - 8;
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    for line in reply.split_inclusive('\n') {
        let mut line = line.to_owned();
        while line.chars().count() > max {
            let head: String = line.chars().take(max).collect();
            line = line.chars().skip(max).collect();
            push(&mut parts, &mut cur, &mut in_code);
            cur.push_str(&head);
        }
        if cur.chars().count() + line.chars().count() > max {
            push(&mut parts, &mut cur, &mut in_code);
        }
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
        }
        cur.push_str(&line);
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim_end().to_owned());
    }
    parts
}

fn push(parts: &mut Vec<String>, cur: &mut String, in_code: &mut bool) {
    if cur.trim().is_empty() {
        cur.clear();
        return;
    }
    // Only the fence reopened by the last part: nothing to send yet.
    if *in_code && cur.trim() == "```" {
        return;
    }
    let mut part = cur.trim_end().to_owned();
    if *in_code {
        part.push_str("\n```");
    }
    parts.push(part);
    cur.clear();
    if *in_code {
        cur.push_str("```\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bot_mention_goes_and_others_become_names() {
        let t = clean(
            "<@42> ask <@!7> and <@8> about it",
            42,
            &[(42, "Atrium".into()), (7, "ivan".into()), (8, "sam".into())],
        );
        assert_eq!(t, "ask @ivan and @sam about it");
    }

    #[test]
    fn thread_names_are_short_first_lines() {
        assert_eq!(
            thread_name("\n  What's due this week?\nmore"),
            "What's due this week?"
        );
        assert_eq!(thread_name(""), "Atrium");
        let long = "x".repeat(100);
        assert_eq!(thread_name(&long).chars().count(), 81);
    }

    #[test]
    fn short_replies_stay_whole() {
        assert_eq!(split("  Done.\n"), vec!["Done."]);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn long_replies_split_at_lines_within_the_limit() {
        let reply = (0..300)
            .map(|i| format!("- task number {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parts = split(&reply);
        assert!(parts.len() > 1);
        for p in &parts {
            assert!(p.chars().count() <= LIMIT);
            assert!(p.starts_with("- task"));
        }
        assert_eq!(parts.join("\n"), reply);
    }

    #[test]
    fn code_blocks_are_closed_and_reopened() {
        let body = "line\n".repeat(600);
        let reply = format!("```\n{body}```");
        let parts = split(&reply);
        assert!(parts.len() > 1);
        for p in &parts {
            assert!(p.chars().count() <= LIMIT);
            assert_eq!(p.matches("```").count() % 2, 0, "{p}");
        }
    }

    #[test]
    fn a_huge_line_in_code_sends_no_empty_block() {
        let reply = format!("```\n{}\n```", "z".repeat(5000));
        let parts = split(&reply);
        for p in &parts {
            assert!(p.chars().count() <= LIMIT);
            assert!(p.contains('z'), "{p:?}");
            assert_eq!(p.matches("```").count() % 2, 0, "{p}");
        }
    }

    #[test]
    fn one_huge_line_is_cut() {
        let parts = split(&"y".repeat(5000));
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.chars().count() <= LIMIT));
    }
}
