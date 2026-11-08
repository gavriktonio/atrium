//! Heading-aware Markdown chunking: about 500–800 tokens per chunk, with
//! overlap between consecutive pieces of one long section.

/// Sizes in estimated tokens (about four characters each).
#[derive(Debug, Clone, Copy)]
pub struct ChunkConfig {
    pub target_tokens: usize,
    pub max_tokens: usize,
    pub overlap_tokens: usize,
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            target_tokens: 600,
            max_tokens: 800,
            overlap_tokens: 80,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Heading path of the chunk's first section, e.g. `Sync > Retries`.
    pub heading: String,
    pub text: String,
}

pub fn estimate_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

struct Section {
    heading: String,
    text: String,
}

fn heading_level(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') || rest.is_empty() {
            return Some((hashes, rest.trim()));
        }
    }
    None
}

/// Splits Markdown into sections at headings (not inside code fences).
fn sections(body: &str) -> Vec<Section> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut current = Section {
        heading: String::new(),
        text: String::new(),
    };
    let mut in_fence = false;
    // Whether `current` has text besides its heading line.
    let mut has_content = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
        }
        let heading = (!in_fence).then(|| heading_level(line)).flatten();
        if let Some((level, title)) = heading {
            // A heading with nothing under it stays with the next section.
            let carried = if has_content {
                out.push(std::mem::replace(
                    &mut current,
                    Section {
                        heading: String::new(),
                        text: String::new(),
                    },
                ));
                String::new()
            } else {
                std::mem::take(&mut current.text)
            };
            stack.retain(|(l, _)| *l < level);
            stack.push((level, title.to_string()));
            current = Section {
                heading: stack
                    .iter()
                    .map(|(_, t)| t.as_str())
                    .collect::<Vec<_>>()
                    .join(" > "),
                text: carried,
            };
            has_content = false;
        } else if !line.trim().is_empty() {
            has_content = true;
        }
        current.text.push_str(line);
        current.text.push('\n');
    }
    if !current.text.trim().is_empty() {
        out.push(current);
    }
    out
}

/// The last `tokens` worth of `text`, starting at a word boundary.
fn tail(text: &str, tokens: usize) -> &str {
    let chars = tokens * 4;
    if text.len() <= chars {
        return text;
    }
    let mut start = text.len() - chars;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    match text[start..].find(char::is_whitespace) {
        Some(i) => text[start + i..].trim_start(),
        None => &text[start..],
    }
}

/// Cuts a single word that is longer than `max` tokens into pieces, at
/// UTF-8 character boundaries.
fn split_word(word: &str, max: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (i, _) in word.char_indices() {
        if count == max * 4 {
            pieces.push(&word[start..i]);
            start = i;
            count = 0;
        }
        count += 1;
    }
    pieces.push(&word[start..]);
    pieces
}

/// Splits text that is too long on its own into pieces of at most `max`
/// tokens: by sentences where possible, then by words, then inside words.
fn split_long(text: &str, max: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut buf = String::new();
    let words = text
        .split_inclusive(char::is_whitespace)
        .flat_map(|w| split_word(w, max));
    for word in words {
        if !buf.is_empty() && estimate_tokens(&buf) + estimate_tokens(word) > max {
            // Prefer cutting after the last sentence end in the buffer.
            let cut = buf
                .rmatch_indices(". ")
                .map(|(i, _)| i + 2)
                .find(|&i| i > buf.len() / 2)
                .unwrap_or(buf.len());
            let rest = buf.split_off(cut);
            pieces.push(std::mem::take(&mut buf).trim().to_string());
            buf = rest;
            if !buf.is_empty() && estimate_tokens(&buf) + estimate_tokens(word) > max {
                pieces.push(std::mem::take(&mut buf).trim().to_string());
            }
        }
        buf.push_str(word);
    }
    if !buf.trim().is_empty() {
        pieces.push(buf.trim().to_string());
    }
    pieces.retain(|p| !p.is_empty());
    pieces
}

const SEPARATOR: &str = "\n\n";

/// Splits one section into pieces of about `target` tokens with overlap,
/// never more than `max` tokens including the overlap.
fn split_section(s: &Section, cfg: &ChunkConfig) -> Vec<Chunk> {
    let mut units: Vec<String> = Vec::new();
    for para in s
        .text
        .split(SEPARATOR)
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if estimate_tokens(para) > cfg.max_tokens {
            units.extend(split_long(para, cfg.target_tokens.min(cfg.max_tokens)));
        } else {
            units.push(para.to_string());
        }
    }
    let joined = |a: &str, b: &str| {
        if a.is_empty() {
            b.to_string()
        } else {
            format!("{a}{SEPARATOR}{b}")
        }
    };
    let mut out: Vec<Chunk> = Vec::new();
    let mut buf = String::new();
    for unit in units {
        if !buf.is_empty() && estimate_tokens(&joined(&buf, &unit)) > cfg.target_tokens {
            // Overlap only as much as still fits under max with the next unit.
            let room = cfg
                .max_tokens
                .saturating_sub(estimate_tokens(&unit) + estimate_tokens(SEPARATOR) + 1);
            let mut overlap = tail(&buf, cfg.overlap_tokens.min(room)).to_string();
            if room == 0 || estimate_tokens(&joined(&overlap, &unit)) > cfg.max_tokens {
                overlap.clear();
            }
            out.push(Chunk {
                heading: s.heading.clone(),
                text: std::mem::take(&mut buf),
            });
            buf = overlap;
        }
        buf = joined(&buf, &unit);
    }
    if !buf.trim().is_empty() {
        out.push(Chunk {
            heading: s.heading.clone(),
            text: buf,
        });
    }
    out
}

/// Chunks a Markdown document. Small neighbouring sections are merged up to
/// the target size; long sections are split with overlap. A chunk never
/// starts in the middle of a section, except for pieces of a long one.
pub fn chunk_markdown(body: &str, cfg: &ChunkConfig) -> Vec<Chunk> {
    // A target above the maximum would let merged sections exceed it.
    let cfg = &ChunkConfig {
        target_tokens: cfg.target_tokens.min(cfg.max_tokens),
        ..*cfg
    };
    let mut out: Vec<Chunk> = Vec::new();
    let mut pending: Option<Chunk> = None;
    for s in sections(body) {
        let tokens = estimate_tokens(&s.text);
        if tokens > cfg.target_tokens {
            out.extend(pending.take());
            out.extend(split_section(&s, cfg));
            continue;
        }
        match &mut pending {
            Some(p) if estimate_tokens(&p.text) + tokens <= cfg.target_tokens => {
                p.text.push('\n');
                p.text.push_str(s.text.trim_end());
            }
            _ => {
                out.extend(pending.take());
                pending = Some(Chunk {
                    heading: s.heading.clone(),
                    text: s.text.trim_end().to_string(),
                });
            }
        }
    }
    out.extend(pending);
    for c in &mut out {
        c.text = c.text.trim().to_string();
    }
    out.retain(|c| !c.text.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para(word: &str, words: usize) -> String {
        vec![word; words].join(" ") + "."
    }

    #[test]
    fn a_target_above_the_maximum_is_clamped() {
        let cfg = ChunkConfig {
            target_tokens: 600,
            max_tokens: 100,
            overlap_tokens: 10,
        };
        let body: String = (0..8)
            .map(|i| format!("## S{i}\n\n{}", para("word", 20)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let c = chunk_markdown(&body, &cfg);
        assert!(c.len() > 1);
        for chunk in &c {
            assert!(
                estimate_tokens(&chunk.text) <= cfg.max_tokens,
                "{}",
                chunk.text
            );
        }
    }

    #[test]
    fn small_doc_is_one_chunk() {
        let c = chunk_markdown(
            "# Title\n\nHello there.\n\n## Part\n\nMore.",
            &ChunkConfig::default(),
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].heading, "Title");
        assert!(c[0].text.contains("## Part"));
    }

    #[test]
    fn big_sections_split_at_headings() {
        let body = format!(
            "# A\n\n{}\n\n# B\n\n{}\n",
            para("alpha", 350),
            para("beta", 350)
        );
        let c = chunk_markdown(&body, &ChunkConfig::default());
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].heading, "A");
        assert_eq!(c[1].heading, "B");
        assert!(!c[0].text.contains("beta"));
    }

    #[test]
    fn long_section_splits_with_overlap_and_bounded_size() {
        let paras: Vec<String> = (0..12).map(|i| para(&format!("w{i}"), 120)).collect();
        let body = format!("# Long\n\n## Inner\n\n{}", paras.join("\n\n"));
        let cfg = ChunkConfig::default();
        let c = chunk_markdown(&body, &cfg);
        assert!(c.len() >= 3, "{} chunks", c.len());
        for ch in &c {
            assert_eq!(ch.heading, "Long > Inner");
            assert!(
                estimate_tokens(&ch.text) <= cfg.max_tokens,
                "{}",
                estimate_tokens(&ch.text)
            );
        }
        // The start of each later chunk repeats the end of the previous one.
        let last_word_prev = c[0].text.split_whitespace().last().unwrap();
        assert!(c[1].text.contains(last_word_prev));
    }

    #[test]
    fn one_giant_paragraph_is_split() {
        let body = para("gamma", 3000);
        let c = chunk_markdown(&body, &ChunkConfig::default());
        assert!(c.len() >= 4);
        assert!(c.iter().all(|ch| estimate_tokens(&ch.text) <= 800));
    }

    /// Max size holds whatever the paragraph sizes, with overlap.
    #[test]
    fn max_is_enforced_with_overlap() {
        let cfg = ChunkConfig::default();
        for unit_words in (40..=900).step_by(37) {
            for big in [unit_words, 790, 799] {
                let paras = [
                    para("aa", unit_words),
                    para("bb", big),
                    para("cc", unit_words / 2 + 1),
                ];
                let body = format!("# S\n\n{}", paras.join("\n\n").repeat(3));
                for c in chunk_markdown(&body, &cfg) {
                    let t = estimate_tokens(&c.text);
                    assert!(
                        t <= cfg.max_tokens,
                        "{t} tokens (unit {unit_words}, big {big})"
                    );
                }
            }
        }
    }

    #[test]
    fn unbroken_strings_are_split_at_char_boundaries() {
        let cfg = ChunkConfig::default();
        for body in [
            "x".repeat(10_000),
            "ä".repeat(10_000),
            "日本".repeat(4_000),
            format!("a {} b", "€".repeat(7_000)),
        ] {
            let chunks = chunk_markdown(&body, &cfg);
            assert!(chunks.len() >= 3);
            for c in &chunks {
                assert!(
                    estimate_tokens(&c.text) <= cfg.max_tokens,
                    "{}",
                    estimate_tokens(&c.text)
                );
            }
            let total: usize = chunks
                .iter()
                .map(|c| c.text.chars().filter(|ch| !ch.is_whitespace()).count())
                .sum();
            assert!(
                total >= body.chars().filter(|ch| !ch.is_whitespace()).count(),
                "nothing is lost"
            );
        }
    }

    #[test]
    fn headings_in_code_fences_are_ignored() {
        let c = chunk_markdown(
            "# Real\n\n```sh\n# not a heading\n```\n",
            &ChunkConfig::default(),
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].heading, "Real");
    }
}
