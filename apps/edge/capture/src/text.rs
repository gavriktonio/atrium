//! Cutting the surrounding text down to size at natural boundaries, and
//! mapping UTF-16 ranges (what accessibility APIs report) to Rust strings.

/// Boundaries to cut at, best first. A cut is only taken in the half of the
/// window farthest from the selection, so a boundary never throws away most
/// of the budget.
const BOUNDARIES: [&str; 4] = ["\n\n", "\n", ". ", " "];

/// Longest word fragment moved into a selection that starts or ends inside a
/// word. A longer run is a script without spaces (Chinese, Japanese), not a
/// cut word.
const MAX_FRAGMENT: usize = 30;

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '’'
}

fn short(fragment: &str) -> bool {
    fragment.chars().count() <= MAX_FRAGMENT
}

/// The start of a word that `before` ends with and `next` continues (a
/// selection that begins mid-word), or `""`.
pub fn cut_word_end<'a>(before: &'a str, next: &str) -> &'a str {
    if !next.chars().next().is_some_and(is_word) {
        return "";
    }
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word(c))
        .last()
        .map_or(before.len(), |(i, _)| i);
    let fragment = &before[start..];
    if short(fragment) { fragment } else { "" }
}

/// The end of a word that `prev` ends with and `after` continues (a
/// selection that ends mid-word), or `""`.
pub fn cut_word_start<'a>(prev: &str, after: &'a str) -> &'a str {
    if !prev.chars().next_back().is_some_and(is_word) {
        return "";
    }
    let end = after
        .char_indices()
        .find(|&(_, c)| !is_word(c))
        .map_or(after.len(), |(i, _)| i);
    let fragment = &after[..end];
    if short(fragment) { fragment } else { "" }
}

/// The first `max` characters of `s`.
pub fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The end of `text` (the part nearest a selection that follows it), at most
/// `max` characters, starting at a paragraph, line, sentence or word
/// boundary when one is close enough.
pub fn trim_before(text: &str, max: usize) -> String {
    let text = text.trim_end();
    let count = text.chars().count();
    if count <= max {
        return text.trim_start().to_owned();
    }
    let start = text
        .char_indices()
        .nth(count - max)
        .map_or(text.len(), |(i, _)| i);
    let window = &text[start..];
    for sep in BOUNDARIES {
        if let Some(pos) = window.find(sep)
            && pos <= window.len() / 2
        {
            return window[pos + sep.len()..].trim_start().to_owned();
        }
    }
    window.trim_start().to_owned()
}

/// The start of `text` (the part nearest a selection before it), at most
/// `max` characters, ending at a boundary when one is close enough.
pub fn trim_after(text: &str, max: usize) -> String {
    let text = text.trim_start();
    let end = text.char_indices().nth(max).map_or(text.len(), |(i, _)| i);
    if end == text.len() {
        return text.trim_end().to_owned();
    }
    let window = &text[..end];
    for sep in BOUNDARIES {
        if let Some(pos) = window.rfind(sep)
            && pos >= window.len() / 2
        {
            // Keep the full stop of a sentence boundary.
            let keep = if sep == ". " { pos + 1 } else { pos };
            return window[..keep].trim_end().to_owned();
        }
    }
    window.trim_end().to_owned()
}

/// Byte offset of UTF-16 offset `idx` in `s`, or `None` when it is past the
/// end or inside a surrogate pair.
pub fn utf16_to_byte(s: &str, idx: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, c) in s.char_indices() {
        if units == idx {
            return Some(byte);
        }
        units += c.len_utf16();
        if units > idx {
            return None;
        }
    }
    (units == idx).then_some(s.len())
}

/// Splits `full` around a UTF-16 range `(location, length)` into the text
/// before, the range itself and the text after.
pub fn split_utf16(full: &str, location: usize, length: usize) -> Option<(&str, &str, &str)> {
    let start = utf16_to_byte(full, location)?;
    let end = utf16_to_byte(full, location.checked_add(length)?)?;
    Some((&full[..start], &full[start..end], &full[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_kept_whole() {
        assert_eq!(trim_before("  one two \n", 50), "one two");
        assert_eq!(trim_after("\n one two  ", 50), "one two");
    }

    #[test]
    fn before_starts_at_a_paragraph_when_close() {
        let text = "old paragraph that is long.\n\nnew paragraph here";
        // The last 30 characters reach back past the break.
        assert_eq!(trim_before(text, 30), "new paragraph here");
    }

    #[test]
    fn before_falls_back_to_a_word_boundary() {
        let text = "alpha beta gamma delta epsilon";
        // The last 12 characters are "elta epsilon": the partial word goes.
        assert_eq!(trim_before(text, 12), "epsilon");
    }

    #[test]
    fn after_ends_at_a_sentence_and_keeps_the_full_stop() {
        let text = "First sentence here. Second sentence is longer";
        assert_eq!(trim_after(text, 30), "First sentence here.");
    }

    #[test]
    fn a_boundary_too_close_to_the_selection_is_ignored() {
        // The only break is right next to the selection: cut mid-word instead
        // of keeping almost nothing.
        let text = format!("{}\n\nx", "a".repeat(40));
        assert_eq!(trim_before(&text, 20).chars().count(), 20);
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let s = "a😀bé";
        assert_eq!(utf16_to_byte(s, 0), Some(0));
        assert_eq!(utf16_to_byte(s, 1), Some(1));
        assert_eq!(utf16_to_byte(s, 2), None, "inside the surrogate pair");
        assert_eq!(utf16_to_byte(s, 3), Some(5));
        assert_eq!(utf16_to_byte(s, 5), Some(s.len()));
        assert_eq!(utf16_to_byte(s, 6), None);
        assert_eq!(split_utf16(s, 3, 1), Some(("a😀", "b", "é")));
        assert_eq!(split_utf16(s, 3, 9), None);
    }

    #[test]
    fn cut_words_are_found_at_both_ends() {
        assert_eq!(cut_word_end("with VPN an", "d document it"), "an");
        assert_eq!(cut_word_end("with VPN ", "and"), "");
        assert_eq!(cut_word_end("with VPN an", " document"), "");
        assert_eq!(cut_word_end("don'", "t go"), "don'");
        assert_eq!(cut_word_start("priori", "ty — Anton"), "ty");
        assert_eq!(cut_word_start("priority", " — Anton"), "");
        assert_eq!(cut_word_start("priority ", "next"), "");
        // A whole paragraph without spaces is not a word.
        let cjk = "会議".repeat(20);
        assert_eq!(cut_word_end(&cjk, "で"), "");
        assert_eq!(cut_word_start("で", &cjk), "");
    }

    #[test]
    fn truncate_counts_characters() {
        assert_eq!(truncate("héllo", 2), "hé");
    }
}
