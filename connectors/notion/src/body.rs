//! Task page bodies as Markdown that can be read and written back
//! (ADR 0017).
//!
//! A body is editable when every block is one Markdown can hold:
//! paragraphs, headings 1–3, bulleted, numbered and to-do lists (nested up
//! to [`MAX_DEPTH`] levels, with any of these inside), quotes, code and
//! dividers. Anything else (images, tables, toggles, callouts, sub-pages,
//! databases, columns, ...) makes it read-only, and it is then rendered by
//! [`crate::content`] for reading. Two kinds of block are never shown and
//! never touched: empty paragraphs (Notion's spacing) and the Atrium key
//! marker.
//!
//! Writing compares the blocks with the new Markdown, top-level block by
//! block: unchanged blocks stay as they are (ids, comments, colours,
//! underlines and mentions included), a changed block of the same type
//! with the same children is updated in place, and the rest is deleted and
//! inserted. Only the text of a changed block is rewritten from Markdown,
//! so formatting Markdown cannot hold (underline, colour) is lost only
//! there. Notion's API (2025-09-03) can only insert after a block, so new
//! blocks at the very top, before unchanged ones, rewrite the whole body.
//!
//! The Markdown is a small, strict dialect, so it reads back exactly as it
//! was written: `**bold**`, `*italic*`, `~~struck~~`, `` `code` `` and
//! `[links](url)` inline; `\` escapes `\ * ` [ ] ~` and line starts that
//! would begin a block; a line break inside a block stays a line break.

use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::api::Block;
use crate::api::write::MAX_TEXT;
use crate::client::NotionError;
use crate::content::BlockSource;

/// Top-level blocks read; a longer body is read-only.
pub const MAX_BLOCKS: usize = 500;
/// Levels of nesting Markdown edits keep (the page's own blocks are level 1).
/// Notion takes two levels below a block in one request.
pub const MAX_DEPTH: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    Bulleted,
    Numbered,
    ToDo { checked: bool },
    Quote,
    Code { language: String },
    Divider,
}

impl Kind {
    fn is_list(&self) -> bool {
        matches!(self, Kind::Bulleted | Kind::Numbered | Kind::ToDo { .. })
    }

    /// Same Notion block type (an update in place can change the rest).
    fn same_type(&self, other: &Kind) -> bool {
        match (self, other) {
            (Kind::Heading(a), Kind::Heading(b)) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }

    fn block_type(&self) -> String {
        match self {
            Kind::Paragraph => "paragraph".into(),
            Kind::Heading(l) => format!("heading_{l}"),
            Kind::Bulleted => "bulleted_list_item".into(),
            Kind::Numbered => "numbered_list_item".into(),
            Kind::ToDo { .. } => "to_do".into(),
            Kind::Quote => "quote".into(),
            Kind::Code { .. } => "code".into(),
            Kind::Divider => "divider".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

/// One block as Markdown sees it, normalised so that a block and its
/// Markdown read back compare equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    pub text: Vec<Run>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn new(kind: Kind, text: Vec<Run>, children: Vec<Node>) -> Self {
        let text = match &kind {
            Kind::Divider => Vec::new(),
            Kind::Code { .. } => {
                let code: String = text.into_iter().map(|r| r.text).collect();
                if code.is_empty() {
                    Vec::new()
                } else {
                    vec![Run {
                        text: code,
                        style: Style::default(),
                    }]
                }
            }
            Kind::Heading(_) => normalize(text, true),
            _ => normalize(text, false),
        };
        Self {
            kind,
            text,
            children,
        }
    }

    fn plain(&self) -> String {
        self.text.iter().map(|r| r.text.as_str()).collect()
    }
}

/// Trims every line, drops empty lines (Markdown would split the block
/// there) and merges runs of the same style. `one_line` joins lines.
fn normalize(runs: Vec<Run>, one_line: bool) -> Vec<Run> {
    let mut chars: Vec<(char, Style)> = runs
        .into_iter()
        .flat_map(|r| {
            let style = r.style;
            r.text
                .chars()
                .map(move |c| (if c == '\r' { '\n' } else { c }, style.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    if one_line {
        for c in &mut chars {
            if c.0 == '\n' {
                c.0 = ' ';
            }
        }
    }
    let mut lines: Vec<&[(char, Style)]> = Vec::new();
    for line in chars.split(|(c, _)| *c == '\n') {
        let start = line.iter().position(|(c, _)| !c.is_whitespace());
        let end = line.iter().rposition(|(c, _)| !c.is_whitespace());
        if let (Some(s), Some(e)) = (start, end) {
            lines.push(&line[s..=e]);
        }
    }
    let mut out: Vec<Run> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            push_char(&mut out, '\n', &Style::default());
        }
        for (c, style) in line.iter() {
            let c = if one_line && c.is_whitespace() {
                ' '
            } else {
                *c
            };
            push_char(&mut out, c, style);
        }
    }
    out
}

fn push_char(out: &mut Vec<Run>, c: char, style: &Style) {
    match out.last_mut() {
        Some(r) if r.style == *style => r.text.push(c),
        _ => out.push(Run {
            text: c.to_string(),
            style: style.clone(),
        }),
    }
}

// ---- Notion blocks → nodes ----

/// The text of a block's `rich_text`, with the styles Markdown can hold.
/// Mentions and equations become their text (a page mention its link).
fn runs_of(v: Option<&Value>) -> Vec<Run> {
    let Some(items) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| {
            let a = item.get("annotations");
            let flag = |k: &str| a.and_then(|a| a.get(k)).and_then(Value::as_bool) == Some(true);
            let link = item
                .get("href")
                .and_then(Value::as_str)
                .or_else(|| {
                    item.get("text")
                        .and_then(|t| t.get("link"))
                        .and_then(|l| l.get("url"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned);
            let text = item
                .get("plain_text")
                .and_then(Value::as_str)
                .or_else(|| {
                    item.get("text")
                        .and_then(|t| t.get("content"))
                        .and_then(Value::as_str)
                })
                .unwrap_or_default()
                .to_owned();
            Run {
                text,
                style: Style {
                    bold: flag("bold"),
                    italic: flag("italic"),
                    strike: flag("strikethrough"),
                    code: flag("code"),
                    link,
                },
            }
        })
        .collect()
}

/// A block Markdown can hold as a node, or why it cannot.
fn node_of(block: &Block, children: Vec<Node>) -> Result<Node, String> {
    let body = block.rest.get(&block.kind).unwrap_or(&Value::Null);
    let kind = match block.kind.as_str() {
        "paragraph" => Kind::Paragraph,
        "heading_1" | "heading_2" | "heading_3" => {
            if body.get("is_toggleable").and_then(Value::as_bool) == Some(true) {
                return Err("a toggle heading".into());
            }
            Kind::Heading(block.kind[8..].parse().unwrap_or(1))
        }
        "bulleted_list_item" => Kind::Bulleted,
        "numbered_list_item" => Kind::Numbered,
        "to_do" => Kind::ToDo {
            checked: body.get("checked").and_then(Value::as_bool) == Some(true),
        },
        "quote" => Kind::Quote,
        "code" => Kind::Code {
            language: body
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("plain text")
                .to_owned(),
        },
        "divider" => Kind::Divider,
        other => return Err(describe(other)),
    };
    if !children.is_empty() && !kind.is_list() {
        return Err(format!(
            "blocks nested under a {}",
            kind.block_type().replace('_', " ")
        ));
    }
    Ok(Node::new(kind, runs_of(body.get("rich_text")), children))
}

fn describe(kind: &str) -> String {
    match kind {
        "image" => "an image".into(),
        "table" => "a table".into(),
        "toggle" => "a toggle".into(),
        "callout" => "a callout".into(),
        "child_page" => "a sub-page".into(),
        "child_database" => "a database".into(),
        "column_list" | "column" => "columns".into(),
        "synced_block" => "a synced block".into(),
        "equation" => "an equation".into(),
        "link_to_page" => "a link to a page".into(),
        "table_of_contents" => "a table of contents".into(),
        other => format!("a {} block", other.replace('_', " ")),
    }
}

/// Never shown, never touched: Notion's empty spacing paragraphs and the
/// Atrium key marker (see the connector's idempotent creates).
fn is_hidden(block: &Block) -> bool {
    if block.kind != "paragraph" || block.has_children {
        return false;
    }
    let text = block.text();
    let text = text.trim();
    text.is_empty() || is_marker(text)
}

fn is_marker(text: &str) -> bool {
    ["atrium-key: ", "lifehub-key: "].iter().any(|p| {
        text.strip_prefix(p)
            .is_some_and(|k| !k.contains(char::is_whitespace))
    })
}

/// A page's top-level blocks: `node` is None for hidden ones.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub node: Option<Node>,
}

#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub items: Vec<Item>,
    /// Why the body cannot be edited as Markdown.
    pub blocker: Option<String>,
}

impl Loaded {
    pub fn nodes(&self) -> Vec<Node> {
        self.items.iter().filter_map(|i| i.node.clone()).collect()
    }
}

/// A block read as a node, or why Markdown cannot hold it.
type Loading<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Result<Node, String>, NotionError>> + Send + 'a>,
>;

/// Reads a page's blocks as nodes; stops at the first one Markdown cannot hold.
pub async fn load<S: BlockSource + ?Sized>(
    source: &S,
    page_id: &str,
) -> Result<Loaded, NotionError> {
    let blocks = source.children(page_id, MAX_BLOCKS + 1).await?;
    let mut out = Loaded::default();
    if blocks.len() > MAX_BLOCKS {
        out.blocker = Some(format!("it is longer than {MAX_BLOCKS} blocks"));
        return Ok(out);
    }
    for block in &blocks {
        if is_hidden(block) {
            out.items.push(Item {
                id: block.id.clone(),
                node: None,
            });
            continue;
        }
        match load_node(source, block, 1).await? {
            Ok(node) => out.items.push(Item {
                id: block.id.clone(),
                node: Some(node),
            }),
            Err(reason) => {
                out.blocker = Some(format!("it has {reason}, which Markdown cannot hold"));
                return Ok(out);
            }
        }
    }
    Ok(out)
}

fn load_node<'a, S: BlockSource + ?Sized>(
    source: &'a S,
    block: &'a Block,
    depth: usize,
) -> Loading<'a> {
    Box::pin(async move {
        let mut children = Vec::new();
        if block.has_children {
            if depth >= MAX_DEPTH {
                return Ok(Err(format!("lists nested more than {MAX_DEPTH} levels")));
            }
            for child in source.children(&block.id, MAX_BLOCKS).await? {
                if is_hidden(&child) {
                    continue;
                }
                match load_node(source, &child, depth + 1).await? {
                    Ok(n) => children.push(n),
                    Err(reason) => return Ok(Err(reason)),
                }
            }
        }
        Ok(node_of(block, children))
    })
}

/// A short, stable fingerprint of a body's Markdown (FNV-1a).
pub fn version(markdown: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in markdown.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Drops the key marker from a body rendered for reading.
pub fn without_marker(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().filter(|l| !is_marker(l.trim())).collect();
    let mut out = lines.join("\n").trim_end().to_owned();
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

// ---- nodes → Markdown ----

/// The nodes as Markdown, ending in a newline unless empty.
pub fn render(nodes: &[Node]) -> String {
    let mut out = lines(nodes).join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn lines(nodes: &[Node]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut number = 0;
    let mut prev: Option<&Node> = None;
    for n in nodes {
        number = if n.kind == Kind::Numbered {
            number + 1
        } else {
            0
        };
        if let Some(p) = prev
            && !(p.kind.is_list() && n.kind.is_list())
        {
            out.push(String::new());
        }
        prev = Some(n);
        match &n.kind {
            Kind::Paragraph => out.extend(inline(&n.text).split('\n').map(escape_line_start)),
            Kind::Heading(l) => out.push(format!(
                "{} {}",
                "#".repeat(usize::from(*l)),
                inline(&n.text)
            )),
            Kind::Quote => out.extend(inline(&n.text).split('\n').map(|l| {
                if l.is_empty() {
                    ">".to_owned()
                } else {
                    format!("> {l}")
                }
            })),
            Kind::Divider => out.push("---".into()),
            Kind::Code { language } => {
                let code = n.plain();
                let fence = "`".repeat(longest_run(&code, '`').max(2) + 1);
                let lang = if language == "plain text" {
                    ""
                } else {
                    language
                };
                out.push(format!("{fence}{lang}"));
                if !code.is_empty() {
                    out.extend(code.split('\n').map(str::to_owned));
                }
                out.push(fence);
            }
            Kind::Bulleted | Kind::Numbered | Kind::ToDo { .. } => {
                let marker = match &n.kind {
                    Kind::Numbered => format!("{number}. "),
                    Kind::ToDo { checked: true } => "- [x] ".into(),
                    Kind::ToDo { checked: false } => "- [ ] ".into(),
                    _ => "- ".into(),
                };
                let indent = " ".repeat(match n.kind {
                    Kind::Numbered => marker.len(),
                    _ => 2,
                });
                let text = inline(&n.text);
                for (i, line) in text.split('\n').enumerate() {
                    if i == 0 {
                        out.push(format!("{marker}{line}").trim_end().to_owned());
                    } else {
                        out.push(format!("{indent}{}", escape_line_start(line)));
                    }
                }
                if let Some(first) = n.children.first()
                    && !first.kind.is_list()
                {
                    out.push(String::new());
                }
                out.extend(lines(&n.children).into_iter().map(|l| {
                    if l.is_empty() {
                        l
                    } else {
                        format!("{indent}{l}")
                    }
                }));
            }
        }
    }
    out
}

fn longest_run(s: &str, ch: char) -> usize {
    let (mut best, mut cur) = (0, 0);
    for c in s.chars() {
        cur = if c == ch { cur + 1 } else { 0 };
        best = best.max(cur);
    }
    best
}

/// A paragraph or continuation line that would start a block reads as text.
fn escape_line_start(line: &str) -> String {
    if line.starts_with(['#', '>', '-', '+']) || is_divider(line) {
        return format!("\\{line}");
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && line[digits..].starts_with(['.', ')']) {
        return format!("{}\\{}", &line[..digits], &line[digits..]);
    }
    line.to_owned()
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '`' | '[' | ']' | '~') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn code_span(text: &str) -> String {
    let fence = "`".repeat(longest_run(text, '`') + 1);
    let spaced = text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty();
    let pad = text.starts_with('`') || text.ends_with('`') || spaced;
    if pad {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn inline(runs: &[Run]) -> String {
    let mut out = String::new();
    for r in runs {
        let s = &r.style;
        if s.link.is_some() {
            out.push('[');
        }
        if s.strike {
            out.push_str("~~");
        }
        if s.bold {
            out.push_str("**");
        }
        if s.italic {
            out.push('*');
        }
        if s.code {
            out.push_str(&code_span(&r.text));
        } else {
            out.push_str(&escape(&r.text));
        }
        if s.italic {
            out.push('*');
        }
        if s.bold {
            out.push_str("**");
        }
        if s.strike {
            out.push_str("~~");
        }
        if let Some(url) = &s.link {
            let _ = write!(out, "]({})", url.replace(' ', "%20").replace(')', "%29"));
        }
    }
    out
}

// ---- Markdown → nodes ----

/// Parses Markdown in the dialect [`render`] writes. Anything it does not
/// recognise is text.
pub fn parse(markdown: &str) -> Vec<Node> {
    let lines: Vec<String> = markdown
        .replace("\r\n", "\n")
        .split('\n')
        .map(expand_tabs)
        .collect();
    parse_lines(&lines)
}

fn expand_tabs(line: &str) -> String {
    let t = line.trim_start_matches([' ', '\t']);
    let lead = &line[..line.len() - t.len()];
    let width: usize = lead.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum();
    format!("{}{t}", " ".repeat(width))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn dedent(line: &str, n: usize) -> String {
    line[n.min(indent_of(line))..].to_owned()
}

fn fence_of(t: &str) -> Option<(char, usize)> {
    let c = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = t.chars().take_while(|x| *x == c).count();
    (n >= 3).then_some((c, n))
}

fn is_divider(t: &str) -> bool {
    let s: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    s.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|m| s.chars().all(|c| c.to_string() == *m))
}

fn heading(t: &str) -> Option<(u8, &str)> {
    let n = t.chars().take_while(|c| *c == '#').count();
    if n == 0 || n > 6 {
        return None;
    }
    let rest = &t[n..];
    if rest.is_empty() || rest.starts_with(' ') {
        Some((n.min(3) as u8, rest.trim()))
    } else {
        None
    }
}

/// A list marker: the item's kind, the marker's width and the item's text.
fn list_marker(t: &str) -> Option<(Kind, usize, &str)> {
    let bullet =
        ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m)) || matches!(t, "-" | "*" | "+");
    if bullet {
        let rest = t.get(2..).unwrap_or("");
        for (mark, checked) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
            if rest == mark {
                return Some((Kind::ToDo { checked }, 2, ""));
            }
            if let Some(r) = rest.strip_prefix(mark).and_then(|r| r.strip_prefix(' ')) {
                return Some((Kind::ToDo { checked }, 2, r));
            }
        }
        return Some((Kind::Bulleted, 2, rest));
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) && t[digits..].starts_with(['.', ')']) {
        let after = &t[digits + 1..];
        if after.is_empty() {
            return Some((Kind::Numbered, digits + 2, ""));
        }
        if let Some(rest) = after.strip_prefix(' ') {
            return Some((Kind::Numbered, digits + 2, rest));
        }
    }
    None
}

fn starts_block(t: &str) -> bool {
    fence_of(t).is_some()
        || is_divider(t)
        || heading(t).is_some()
        || t.starts_with('>')
        || list_marker(t).is_some()
}

fn parse_lines(lines: &[String]) -> Vec<Node> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        let t = line.trim();
        let indent = indent_of(line);
        if t.is_empty() {
            i += 1;
            continue;
        }
        if let Some((c, n)) = fence_of(t) {
            let info = t[n..].trim();
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = lines[i].trim();
                i += 1;
                if l.len() >= n && l.chars().all(|x| x == c) {
                    break;
                }
                code.push(dedent(&lines[i - 1], indent));
            }
            let text = vec![Run {
                text: code.join("\n"),
                style: Style::default(),
            }];
            out.push(Node::new(
                Kind::Code {
                    language: language(info),
                },
                text,
                Vec::new(),
            ));
            continue;
        }
        if is_divider(t) {
            out.push(Node::new(Kind::Divider, Vec::new(), Vec::new()));
            i += 1;
            continue;
        }
        if let Some((level, text)) = heading(t) {
            out.push(Node::new(
                Kind::Heading(level),
                parse_inline(text),
                Vec::new(),
            ));
            i += 1;
            continue;
        }
        if t.starts_with('>') {
            let mut quoted = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('>') {
                let l = &lines[i].trim()[1..];
                quoted.push(l.strip_prefix(' ').unwrap_or(l).to_owned());
                i += 1;
            }
            out.push(Node::new(
                Kind::Quote,
                parse_inline(&quoted.join("\n")),
                Vec::new(),
            ));
            continue;
        }
        if let Some((kind, width, rest)) = list_marker(t) {
            let item_indent = indent + width;
            let mut text = vec![rest.to_owned()];
            let mut body: Vec<String> = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = &lines[i];
                let lt = l.trim();
                if lt.is_empty() {
                    body.push(String::new());
                    i += 1;
                    continue;
                }
                let li = indent_of(l);
                if li >= indent + 2 {
                    let de = dedent(l, item_indent);
                    if body.is_empty() && !starts_block(de.trim()) {
                        text.push(lt.to_owned());
                    } else {
                        body.push(de);
                    }
                    i += 1;
                    continue;
                }
                if body.is_empty() && !starts_block(lt) {
                    // A lazy continuation line.
                    text.push(lt.to_owned());
                    i += 1;
                    continue;
                }
                break;
            }
            out.push(Node::new(
                kind,
                parse_inline(&text.join("\n")),
                parse_lines(&body),
            ));
            continue;
        }
        let mut para = vec![t.to_owned()];
        i += 1;
        while i < lines.len() {
            let lt = lines[i].trim();
            if lt.is_empty() || starts_block(lt) {
                break;
            }
            para.push(lt.to_owned());
            i += 1;
        }
        out.push(Node::new(
            Kind::Paragraph,
            parse_inline(&para.join("\n")),
            Vec::new(),
        ));
    }
    out
}

/// Notion's name for a code language, `plain text` when it has none.
fn language(info: &str) -> String {
    let l = info.split_whitespace().next().unwrap_or("").to_lowercase();
    let alias = match l.as_str() {
        "" | "text" | "txt" | "plain" => "plain text",
        "js" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "rs" => "rust",
        "sh" | "zsh" | "console" => "shell",
        "yml" => "yaml",
        "md" => "markdown",
        "rb" => "ruby",
        "kt" => "kotlin",
        "cs" | "csharp" => "c#",
        "cpp" | "cxx" => "c++",
        "golang" => "go",
        "ps1" | "pwsh" => "powershell",
        "objc" => "objective-c",
        other => other,
    };
    const NOTION: &[&str] = &[
        "abap",
        "arduino",
        "bash",
        "basic",
        "c",
        "clojure",
        "coffeescript",
        "c++",
        "c#",
        "css",
        "dart",
        "diff",
        "docker",
        "elixir",
        "elm",
        "erlang",
        "flow",
        "fortran",
        "f#",
        "gherkin",
        "glsl",
        "go",
        "graphql",
        "groovy",
        "haskell",
        "html",
        "java",
        "javascript",
        "json",
        "julia",
        "kotlin",
        "latex",
        "less",
        "lisp",
        "livescript",
        "lua",
        "makefile",
        "markdown",
        "markup",
        "matlab",
        "mermaid",
        "nix",
        "objective-c",
        "ocaml",
        "pascal",
        "perl",
        "php",
        "plain text",
        "powershell",
        "prolog",
        "protobuf",
        "python",
        "r",
        "reason",
        "ruby",
        "rust",
        "sass",
        "scala",
        "scheme",
        "scss",
        "shell",
        "sql",
        "swift",
        "typescript",
        "vb.net",
        "verilog",
        "vhdl",
        "visual basic",
        "webassembly",
        "xml",
        "yaml",
    ];
    if NOTION.contains(&alias) {
        alias.to_owned()
    } else {
        "plain text".to_owned()
    }
}

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation()
}

/// Inline Markdown as styled runs. Markers toggle a style when they can
/// close it, or when a matching marker follows; otherwise they are text.
pub fn parse_inline(text: &str) -> Vec<Run> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Run> = Vec::new();
    let mut style = Style::default();
    // Where the current link's text ends, and what follows to skip.
    let mut link_end: Option<(usize, usize)> = None;
    let mut i = 0;
    let rest_has = |from: usize, pat: &str| -> bool {
        let s: String = chars[from..].iter().collect();
        unescaped_find(&s, pat).is_some()
    };
    while i < chars.len() {
        if let Some((end, skip)) = link_end
            && i == end
        {
            style.link = None;
            link_end = None;
            i = skip;
            continue;
        }
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && is_punct(chars[i + 1]) {
            push_char(&mut out, chars[i + 1], &style);
            i += 2;
            continue;
        }
        if c == '`' {
            let n = chars[i..].iter().take_while(|x| **x == '`').count();
            if let Some((start, end)) = code_close(&chars, i + n, n) {
                let mut code: String = chars[start..end].iter().collect();
                if code.len() >= 2
                    && code.starts_with(' ')
                    && code.ends_with(' ')
                    && code.trim() != ""
                {
                    code = code[1..code.len() - 1].to_owned();
                }
                let s = Style {
                    code: true,
                    ..style.clone()
                };
                for ch in code.chars() {
                    push_char(&mut out, ch, &s);
                }
                i = end + n;
                continue;
            }
            for _ in 0..n {
                push_char(&mut out, '`', &style);
            }
            i += n;
            continue;
        }
        if c == '*' {
            let mut k = chars[i..].iter().take_while(|x| **x == '*').count();
            i += k;
            // Close what is open first, then open the rest.
            if style.bold && style.italic && k >= 3 {
                style.bold = false;
                style.italic = false;
                k -= 3;
            } else if style.bold && k >= 2 {
                style.bold = false;
                k -= 2;
            } else if style.italic && k >= 1 {
                style.italic = false;
                k -= 1;
            }
            if k >= 2 && !style.bold && rest_has(i, "**") {
                style.bold = true;
                k -= 2;
            }
            if k >= 1 && !style.italic && rest_has(i, "*") {
                style.italic = true;
                k -= 1;
            }
            for _ in 0..k {
                push_char(&mut out, '*', &style);
            }
            continue;
        }
        if c == '~' && chars.get(i + 1) == Some(&'~') {
            i += 2;
            if style.strike {
                style.strike = false;
            } else if rest_has(i, "~~") {
                style.strike = true;
            } else {
                push_char(&mut out, '~', &style);
                push_char(&mut out, '~', &style);
            }
            continue;
        }
        if c == '['
            && style.link.is_none()
            && let Some((text_end, url, skip)) = link_at(&chars, i)
        {
            style.link = Some(url);
            link_end = Some((text_end, skip));
            i += 1;
            continue;
        }
        push_char(&mut out, c, &style);
        i += 1;
    }
    out
}

/// The first unescaped `pat` in `s`.
fn unescaped_find(s: &str, pat: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if s[i..].starts_with(pat) {
            return Some(i);
        }
    }
    None
}

/// The span of a code span's content, closed by exactly `n` backticks.
fn code_close(chars: &[char], from: usize, n: usize) -> Option<(usize, usize)> {
    let mut j = from;
    while j < chars.len() {
        if chars[j] == '`' {
            let m = chars[j..].iter().take_while(|x| **x == '`').count();
            if m == n {
                return Some((from, j));
            }
            j += m;
        } else {
            j += 1;
        }
    }
    None
}

/// For `[` at `i`: where the link text ends, its URL, and where the link ends.
fn link_at(chars: &[char], i: usize) -> Option<(usize, String, usize)> {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '`' => {
                let n = chars[j..].iter().take_while(|x| **x == '`').count();
                j = code_close(chars, j + n, n).map_or(j + n, |(_, end)| end + n);
            }
            ']' => break,
            '[' => return None,
            _ => j += 1,
        }
    }
    if chars.get(j) != Some(&']') || chars.get(j + 1) != Some(&'(') {
        return None;
    }
    let close = chars[j + 2..].iter().position(|c| *c == ')')? + j + 2;
    let url: String = chars[j + 2..close].iter().collect();
    let url = url.trim();
    if url.is_empty() || url.contains(char::is_whitespace) {
        return None;
    }
    Some((j, url.replace("%29", ")").replace("%20", " "), close + 1))
}

// ---- nodes → Notion blocks ----

fn can_link(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")
}

fn rich_text(runs: &[Run]) -> Value {
    let mut items = Vec::new();
    for r in runs {
        let chars: Vec<char> = r.text.chars().collect();
        for chunk in chars.chunks(MAX_TEXT) {
            let link = r
                .style
                .link
                .as_deref()
                .filter(|u| can_link(u) && u.len() <= MAX_TEXT)
                .map(|u| json!({ "url": u }));
            items.push(json!({
                "type": "text",
                "text": { "content": chunk.iter().collect::<String>(), "link": link },
                "annotations": {
                    "bold": r.style.bold,
                    "italic": r.style.italic,
                    "strikethrough": r.style.strike,
                    "code": r.style.code,
                },
            }));
        }
    }
    items.truncate(100);
    Value::Array(items)
}

/// The type-specific body of a block (`{ rich_text, checked, ... }`),
/// without children.
fn block_body(n: &Node) -> Value {
    match &n.kind {
        Kind::Divider => json!({}),
        Kind::ToDo { checked } => json!({ "rich_text": rich_text(&n.text), "checked": checked }),
        Kind::Code { language } => json!({ "rich_text": rich_text(&n.text), "language": language }),
        _ => json!({ "rich_text": rich_text(&n.text) }),
    }
}

/// A node as a Notion block to create, with its children.
pub fn block_json(n: &Node) -> Value {
    let ty = n.kind.block_type();
    let mut body = block_body(n);
    if !n.children.is_empty() {
        body["children"] = Value::Array(n.children.iter().map(block_json).collect());
    }
    json!({ "object": "block", "type": ty, ty.clone(): body })
}

/// The payload that updates block `n` in place (`PATCH /v1/blocks/{id}`).
pub fn update_json(n: &Node) -> Value {
    json!({ n.kind.block_type(): block_body(n) })
}

/// Moves children nested deeper than `max` levels up beside their parent,
/// so Notion takes them in one request.
pub fn limit_depth(nodes: Vec<Node>, max: usize) -> Vec<Node> {
    fn go(nodes: Vec<Node>, level: usize, max: usize) -> Vec<Node> {
        let mut out = Vec::new();
        for mut n in nodes {
            let children = std::mem::take(&mut n.children);
            if level >= max {
                out.push(n);
                out.extend(go(children, level, max));
            } else {
                n.children = go(children, level + 1, max);
                out.push(n);
            }
        }
        out
    }
    go(nodes, 1, max.max(1))
}

// ---- the edit plan ----

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Rewrite a block's text (and checked, language) in place.
    Update {
        id: String,
        node: Node,
    },
    Delete {
        id: String,
    },
    /// Insert after a block, or at the end of the page when `after` is None.
    Insert {
        after: Option<String>,
        nodes: Vec<Node>,
    },
}

/// What turns the visible blocks `old` (id, node) into `new`.
pub fn plan(old: &[(String, Node)], new: &[Node]) -> Vec<Op> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|((_, o), n)| o == *n)
        .count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|((_, o), n)| o == *n)
        .count();
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut anchor = prefix.checked_sub(1).map(|i| old[i].0.clone());
    let mut ops = Vec::new();
    let mut pending: Vec<Node> = Vec::new();
    let flush = |ops: &mut Vec<Op>, pending: &mut Vec<Node>, anchor: &Option<String>| {
        if !pending.is_empty() {
            ops.push(Op::Insert {
                after: anchor.clone(),
                nodes: std::mem::take(pending),
            });
        }
    };
    for i in 0..old_mid.len().max(new_mid.len()) {
        match (old_mid.get(i), new_mid.get(i)) {
            (Some((id, o)), Some(n)) if o.kind.same_type(&n.kind) && o.children == n.children => {
                flush(&mut ops, &mut pending, &anchor);
                ops.push(Op::Update {
                    id: id.clone(),
                    node: n.clone(),
                });
                anchor = Some(id.clone());
            }
            (Some((id, _)), n) => {
                ops.push(Op::Delete { id: id.clone() });
                pending.extend(n.cloned());
            }
            (None, Some(n)) => pending.push(n.clone()),
            (None, None) => {}
        }
    }
    let at_start = anchor.is_none() && !pending.is_empty();
    flush(&mut ops, &mut pending, &anchor);
    // Notion can only append or insert after a block: new blocks before
    // ones that stay mean rewriting the body from the top.
    if at_start && suffix > 0 {
        let mut ops: Vec<Op> = old
            .iter()
            .map(|(id, _)| Op::Delete { id: id.clone() })
            .collect();
        ops.push(Op::Insert {
            after: None,
            nodes: new.to_vec(),
        });
        return ops;
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(md: &str) {
        let nodes = parse(md);
        let again = render(&nodes);
        assert_eq!(parse(&again), nodes, "{md:?} → {again:?}");
        assert_eq!(render(&parse(&again)), again);
    }

    #[test]
    fn parses_blocks() {
        let md = "# Plan\n\nFirst line\nsecond line\n\n- one\n- two\n  - nested\n1. first\n2. second\n- [ ] open\n- [x] done\n\n> quoted\n> more\n\n```rust\nfn main() {}\n```\n\n---\n";
        let n = parse(md);
        let kinds: Vec<&Kind> = n.iter().map(|n| &n.kind).collect();
        assert_eq!(
            kinds,
            [
                &Kind::Heading(1),
                &Kind::Paragraph,
                &Kind::Bulleted,
                &Kind::Bulleted,
                &Kind::Numbered,
                &Kind::Numbered,
                &Kind::ToDo { checked: false },
                &Kind::ToDo { checked: true },
                &Kind::Quote,
                &Kind::Code {
                    language: "rust".into()
                },
                &Kind::Divider,
            ]
        );
        assert_eq!(n[1].plain(), "First line\nsecond line");
        assert_eq!(n[3].children[0].plain(), "nested");
        assert_eq!(n[8].plain(), "quoted\nmore");
        assert_eq!(n[9].plain(), "fn main() {}");
        assert_eq!(render(&n), md);
    }

    #[test]
    fn inline_styles_round_trip() {
        let runs = parse_inline(
            "a **bold** *it* ***both*** ~~gone~~ `x*y` [link](https://e.x/a) \\*lit\\*",
        );
        let styled = |t: &str| runs.iter().find(|r| r.text == t).unwrap().style.clone();
        assert!(styled("bold").bold);
        assert!(styled("it").italic);
        assert!(styled("both").bold && styled("both").italic);
        assert!(styled("gone").strike);
        assert!(styled("x*y").code);
        assert_eq!(styled("link").link.as_deref(), Some("https://e.x/a"));
        assert!(runs.iter().any(|r| r.text.ends_with("*lit*")));
        for md in [
            "plain *and **mixed*** text",
            "**a** *b* **c**",
            "x `` a`b `` y",
            "[**bold link**](https://e.x) after",
            "5 * 3 = 15, a_b, ~1 min",
            "- not a list\n\\# not a heading\n1\\. not numbered",
        ] {
            round_trip(md);
        }
    }

    #[test]
    fn unmatched_markers_are_text() {
        let runs = parse_inline("5 * 3 and ~~ alone and [not a link]");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "5 * 3 and ~~ alone and [not a link]");
    }

    #[test]
    fn text_that_looks_like_markdown_is_escaped() {
        let n = Node::new(
            Kind::Paragraph,
            vec![Run {
                text: "- [ ] not a task *really*\n# nor a heading\n2. nor a number".into(),
                style: Style::default(),
            }],
            Vec::new(),
        );
        let md = render(std::slice::from_ref(&n));
        assert_eq!(parse(&md), vec![n]);
    }

    #[test]
    fn adjacent_styles_round_trip() {
        let run = |t: &str, bold, italic, strike| Run {
            text: t.into(),
            style: Style {
                bold,
                italic,
                strike,
                ..Style::default()
            },
        };
        let n = Node::new(
            Kind::Paragraph,
            vec![
                run("a", false, true, false),
                run("b", true, true, false),
                run("c", true, false, true),
                run("d", true, true, true),
                run("e", false, false, false),
            ],
            Vec::new(),
        );
        let md = render(std::slice::from_ref(&n));
        assert_eq!(parse(&md), vec![n], "{md}");
    }

    #[test]
    fn lists_with_children_and_continuations() {
        round_trip("- a\n  continued\n  - b\n    - c\n\n  para under a\n- d\n");
        round_trip("10. ten\n11. eleven\n    - child\n");
        let n = parse("- a\nlazy\n- b");
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].plain(), "a\nlazy");
    }

    #[test]
    fn normalises_whitespace_and_blank_lines() {
        let n = Node::new(
            Kind::Paragraph,
            vec![Run {
                text: "  a  \n\n  b ".into(),
                style: Style::default(),
            }],
            Vec::new(),
        );
        assert_eq!(n.plain(), "a\nb");
        let h = Node::new(
            Kind::Heading(2),
            vec![Run {
                text: "one\ntwo".into(),
                style: Style::default(),
            }],
            Vec::new(),
        );
        assert_eq!(render(&[h]), "## one two\n");
    }

    #[test]
    fn code_languages() {
        assert_eq!(language("js"), "javascript");
        assert_eq!(language(""), "plain text");
        assert_eq!(language("klingon"), "plain text");
        round_trip("````\nhas ``` inside\n````\n");
    }

    #[test]
    fn limits_depth() {
        let deep = parse("- a\n  - b\n    - c\n      - d\n");
        let flat = limit_depth(deep, 3);
        assert_eq!(flat[0].children[0].children.len(), 2);
        assert!(
            flat[0].children[0]
                .children
                .iter()
                .all(|n| n.children.is_empty())
        );
    }

    fn ids(md: &str) -> Vec<(String, Node)> {
        parse(md)
            .into_iter()
            .enumerate()
            .map(|(i, n)| (format!("b{i}"), n))
            .collect()
    }

    #[test]
    fn plan_keeps_unchanged_blocks() {
        let old = ids("A\n\nB\n\nC\n");
        assert_eq!(plan(&old, &parse("A\n\nB\n\nC\n")), []);
        assert_eq!(
            plan(&old, &parse("A\n\nB2\n\nC\n")),
            [Op::Update {
                id: "b1".into(),
                node: parse("B2")[0].clone()
            }]
        );
        assert_eq!(
            plan(&old, &parse("A\n\nC\n")),
            [Op::Delete { id: "b1".into() }]
        );
        assert_eq!(
            plan(&old, &parse("A\n\nB\n\nX\n\nC\n")),
            [Op::Insert {
                after: Some("b1".into()),
                nodes: parse("X")
            }]
        );
        assert_eq!(
            plan(&old, &parse("A\n\n# B\n\nC\n")),
            [
                Op::Delete { id: "b1".into() },
                Op::Insert {
                    after: Some("b0".into()),
                    nodes: parse("# B")
                }
            ]
        );
        assert_eq!(
            plan(&old, &parse("A\n\nB\n\nC\n\nD\n")),
            [Op::Insert {
                after: Some("b2".into()),
                nodes: parse("D")
            }]
        );
    }

    #[test]
    fn plan_rewrites_when_inserting_at_the_top() {
        let old = ids("A\n\nB\n");
        let ops = plan(&old, &parse("# New\n\nA\n\nB\n"));
        assert_eq!(ops.len(), 3);
        assert!(matches!(&ops[2], Op::Insert { after: None, nodes } if nodes.len() == 3));
        // A changed first block of the same type is updated, not rewritten.
        assert_eq!(
            plan(&old, &parse("A2\n\nB\n")),
            [Op::Update {
                id: "b0".into(),
                node: parse("A2")[0].clone()
            }]
        );
        // From an empty body, appending is enough.
        assert_eq!(
            plan(&[], &parse("X\n")),
            [Op::Insert {
                after: None,
                nodes: parse("X")
            }]
        );
    }

    #[test]
    fn notion_blocks_read_as_nodes() {
        let block: Block = serde_json::from_value(json!({
            "id": "b1", "type": "paragraph", "has_children": false,
            "paragraph": { "rich_text": [
                { "type": "text", "plain_text": "Hi ", "annotations": { "bold": true } },
                { "type": "mention", "plain_text": "Page", "href": "https://www.notion.so/abc" },
                { "type": "text", "plain_text": " there", "annotations": { "underline": true, "color": "red" } }
            ] }
        }))
        .unwrap();
        let n = node_of(&block, Vec::new()).unwrap();
        assert_eq!(
            render(std::slice::from_ref(&n)),
            "**Hi **[Page](https://www.notion.so/abc) there\n"
        );
        assert_eq!(parse(&render(std::slice::from_ref(&n))), vec![n.clone()]);
        let json = block_json(&n);
        assert_eq!(
            json["paragraph"]["rich_text"][0]["annotations"]["bold"],
            true
        );
        assert_eq!(
            json["paragraph"]["rich_text"][1]["text"]["link"]["url"],
            "https://www.notion.so/abc"
        );
        let image: Block = serde_json::from_value(json!({
            "id": "b2", "type": "image", "has_children": false, "image": {}
        }))
        .unwrap();
        assert_eq!(node_of(&image, Vec::new()).unwrap_err(), "an image");
    }

    #[test]
    fn markers_and_spacing_are_hidden() {
        let para = |text: &str| -> Block {
            serde_json::from_value(json!({
                "id": "p", "type": "paragraph", "has_children": false,
                "paragraph": { "rich_text": [{ "type": "text", "plain_text": text }] }
            }))
            .unwrap()
        };
        assert!(is_hidden(&para("")));
        assert!(is_hidden(&para("atrium-key: agent:x:123")));
        assert!(!is_hidden(&para("atrium-key: has spaces")));
        assert!(!is_hidden(&para("text")));
        assert_eq!(without_marker("Body\n\natrium-key: k-1\n"), "Body\n");
    }
}
