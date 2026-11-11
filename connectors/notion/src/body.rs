//! Task page bodies as Markdown that can be read and written back
//! (ADR 0017, ADR 0021).
//!
//! A body is editable when every block is one this Markdown can hold:
//! paragraphs, headings 1–3, toggle headings, bulleted, numbered and to-do
//! lists, toggles and callouts (each with blocks inside, nested up to
//! [`MAX_DEPTH`] levels), quotes, code, equations, dividers, tables, a
//! table of contents, bookmarks, embeds, and images, videos, audio, PDFs
//! and files given by URL. Anything else (uploaded files, sub-pages,
//! databases, columns, synced blocks, ...) makes it read-only, and it is
//! then rendered by [`crate::content`] for reading. Two kinds of block are
//! never shown and never touched: empty paragraphs (Notion's spacing) and
//! the Atrium key marker.
//!
//! Writing compares the blocks with the new Markdown, top-level block by
//! block: unchanged blocks stay as they are (ids, comments and colours
//! included), a changed block of the same type with the same children is
//! updated in place, and the rest is deleted and inserted. Only the text
//! of a changed block is rewritten from Markdown, so a block's own colour
//! is kept. Notion's API (2025-09-03) can only insert after a block, so
//! new blocks at the very top, before unchanged ones, rewrite the whole
//! body.
//!
//! The Markdown is a strict dialect of Notion-flavored Markdown, so it
//! reads back exactly as it was written:
//! - inline: `**bold**`, `*italic*`, `~~struck~~`, `` `code` ``,
//!   `[links](url)`, `<u>underline</u>`, `<span color="red">colour</span>`
//!   (`red_bg` for a background), `$x^2$` equations, and mentions:
//!   `<mention url="https://www.notion.so/<id>">Page</mention>`,
//!   `<mention url="user://<id>">@Name</mention>` and
//!   `<date start="2026-11-11" end="2026-11-12" />`;
//! - `\` escapes punctuation and line starts that would begin a block; a
//!   line break inside a block stays a line break;
//! - containers: `<toggle>`, `<toggle heading="h2">` and
//!   `<callout icon="💡">` on a line of their own, then the title, a blank
//!   line, the blocks inside, and the closing tag;
//! - `$$` lines around an equation; `<table-of-contents />`;
//!   `![caption](url)` for an image and `<video source="url">caption</video>`
//!   (likewise `audio`, `pdf`, `file`, `bookmark`, `embed`);
//! - tables: a pipe table when the first row is a header, otherwise
//!   `<table header-row="false" header-column="false">` with one
//!   `<tr><td>…</td></tr>` line per row.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Image,
    Video,
    Audio,
    Pdf,
    File,
    Bookmark,
    Embed,
}

impl Media {
    const ALL: [Media; 7] = [
        Media::Image,
        Media::Video,
        Media::Audio,
        Media::Pdf,
        Media::File,
        Media::Bookmark,
        Media::Embed,
    ];

    /// The Notion block type, which is also the Markdown tag.
    fn name(self) -> &'static str {
        match self {
            Media::Image => "image",
            Media::Video => "video",
            Media::Audio => "audio",
            Media::Pdf => "pdf",
            Media::File => "file",
            Media::Bookmark => "bookmark",
            Media::Embed => "embed",
        }
    }

    fn from_name(name: &str) -> Option<Media> {
        Self::ALL.into_iter().find(|m| m.name() == name)
    }

    /// Hosted files: an `external` URL, not a bare one.
    fn is_file(self) -> bool {
        !matches!(self, Media::Bookmark | Media::Embed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    /// A heading with blocks folded under it.
    ToggleHeading(u8),
    Bulleted,
    Numbered,
    ToDo {
        checked: bool,
    },
    Toggle,
    Quote,
    /// An emoji icon, if any.
    Callout {
        icon: Option<String>,
    },
    Code {
        language: String,
    },
    /// The TeX expression is the node's text.
    Equation,
    Divider,
    TableOfContents,
    /// A file by URL, a bookmark or an embed; the caption is the node's text.
    Media {
        media: Media,
        url: String,
    },
    /// Its children are its rows.
    Table {
        header_row: bool,
        header_col: bool,
    },
    TableRow {
        cells: Vec<Vec<Run>>,
    },
}

impl Kind {
    fn is_list(&self) -> bool {
        matches!(self, Kind::Bulleted | Kind::Numbered | Kind::ToDo { .. })
    }

    /// Blocks that can hold others (a table holds only rows).
    fn holds_children(&self) -> bool {
        self.is_list()
            || matches!(
                self,
                Kind::Toggle | Kind::ToggleHeading(_) | Kind::Callout { .. } | Kind::Table { .. }
            )
    }

    /// Same Notion block type (an update in place can change the rest).
    fn same_type(&self, other: &Kind) -> bool {
        match (self, other) {
            (Kind::Heading(a), Kind::Heading(b)) => a == b,
            (Kind::ToggleHeading(a), Kind::ToggleHeading(b)) => a == b,
            (Kind::Media { media: a, .. }, Kind::Media { media: b, .. }) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }

    fn block_type(&self) -> String {
        match self {
            Kind::Paragraph => "paragraph".into(),
            Kind::Heading(l) | Kind::ToggleHeading(l) => format!("heading_{l}"),
            Kind::Bulleted => "bulleted_list_item".into(),
            Kind::Numbered => "numbered_list_item".into(),
            Kind::ToDo { .. } => "to_do".into(),
            Kind::Toggle => "toggle".into(),
            Kind::Quote => "quote".into(),
            Kind::Callout { .. } => "callout".into(),
            Kind::Code { .. } => "code".into(),
            Kind::Equation => "equation".into(),
            Kind::Divider => "divider".into(),
            Kind::TableOfContents => "table_of_contents".into(),
            Kind::Media { media, .. } => media.name().into(),
            Kind::Table { .. } => "table".into(),
            Kind::TableRow { .. } => "table_row".into(),
        }
    }
}

/// A mention in rich text. Ids are kept without dashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    Page(String),
    Database(String),
    User(String),
    Date { start: String, end: Option<String> },
}

impl Mention {
    /// A date's text, which stands in for Notion's localised one.
    fn date_text(start: &str, end: Option<&str>) -> String {
        match end {
            Some(e) => format!("{start} → {e}"),
            None => start.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub underline: bool,
    pub code: bool,
    /// A Notion colour (`red`, `red_background`); None is the default.
    pub color: Option<String>,
    pub link: Option<String>,
    /// The run is a TeX expression.
    pub equation: bool,
    pub mention: Option<Mention>,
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
            Kind::Divider | Kind::TableOfContents | Kind::Table { .. } | Kind::TableRow { .. } => {
                Vec::new()
            }
            Kind::Code { .. } | Kind::Equation => {
                let code: String = text.into_iter().map(|r| r.text).collect();
                let code = if matches!(kind, Kind::Equation) {
                    code.trim().to_owned()
                } else {
                    code
                };
                if code.is_empty() {
                    Vec::new()
                } else {
                    vec![Run {
                        text: code,
                        style: Style::default(),
                    }]
                }
            }
            Kind::Heading(_) | Kind::ToggleHeading(_) | Kind::Media { .. } => normalize(text, true),
            _ => normalize(text, false),
        };
        let kind = match kind {
            Kind::TableRow { cells } => Kind::TableRow {
                cells: cells.into_iter().map(|c| normalize(c, true)).collect(),
            },
            k => k,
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
/// there) and merges runs of the same style. `one_line` joins lines. A
/// mention or an equation stays a run of its own, even next to an equal one.
fn normalize(runs: Vec<Run>, one_line: bool) -> Vec<Run> {
    let mut chars: Vec<(char, Style, Option<usize>)> = runs
        .into_iter()
        .enumerate()
        .flat_map(|(n, r)| {
            let style = r.style;
            let atom = is_atom(&style).then_some(n);
            r.text
                .chars()
                .map(move |c| (if c == '\r' { '\n' } else { c }, style.clone(), atom))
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
    let mut lines: Vec<&[(char, Style, Option<usize>)]> = Vec::new();
    for line in chars.split(|(c, _, _)| *c == '\n') {
        let start = line.iter().position(|(c, _, _)| !c.is_whitespace());
        let end = line.iter().rposition(|(c, _, _)| !c.is_whitespace());
        if let (Some(s), Some(e)) = (start, end) {
            lines.push(&line[s..=e]);
        }
    }
    let mut out: Vec<Run> = Vec::new();
    let mut last_atom = None;
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            push_char(&mut out, '\n', &Style::default());
            last_atom = None;
        }
        for (c, style, atom) in line.iter() {
            let c = if one_line && c.is_whitespace() {
                ' '
            } else {
                *c
            };
            match out.last_mut() {
                Some(r) if atom.is_some() && *atom == last_atom => r.text.push(c),
                _ if atom.is_some() => out.push(Run {
                    text: c.to_string(),
                    style: style.clone(),
                }),
                _ => push_char(&mut out, c, style),
            }
            last_atom = *atom;
        }
    }
    out
}

/// A run that is one thing in Notion: a mention or an equation.
fn is_atom(style: &Style) -> bool {
    style.mention.is_some() || style.equation
}

fn push_char(out: &mut Vec<Run>, c: char, style: &Style) {
    match out.last_mut() {
        Some(r) if r.style == *style && !is_atom(style) => r.text.push(c),
        _ => out.push(Run {
            text: c.to_string(),
            style: style.clone(),
        }),
    }
}

fn push_str(out: &mut Vec<Run>, s: &str, style: &Style) {
    for c in s.chars() {
        push_char(out, c, style);
    }
}

// ---- Notion blocks → nodes ----

const COLORS: &[&str] = &[
    "gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red",
];

/// A Notion colour from Markdown (`red`, `red_bg` or `red_background`).
fn notion_color(c: &str) -> Option<String> {
    let (base, bg) = match c
        .strip_suffix("_bg")
        .or_else(|| c.strip_suffix("_background"))
    {
        Some(b) => (b, true),
        None => (c, false),
    };
    COLORS.contains(&base).then(|| {
        if bg {
            format!("{base}_background")
        } else {
            base.to_owned()
        }
    })
}

/// A Notion id without dashes, lowercased.
fn plain_id(id: &str) -> String {
    id.chars()
        .filter(|c| *c != '-')
        .collect::<String>()
        .to_lowercase()
}

/// The mention a rich text item makes, if it is one Markdown can hold.
fn mention_of(item: &Value) -> Option<Mention> {
    let m = item.get("mention")?;
    let id = |k: &str| {
        m.get(k)
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .map(plain_id)
    };
    match m.get("type").and_then(Value::as_str)? {
        "page" => id("page").map(Mention::Page),
        "database" => id("database").map(Mention::Database),
        "user" => id("user").map(Mention::User),
        "date" => {
            let d = m.get("date")?;
            Some(Mention::Date {
                start: d.get("start").and_then(Value::as_str)?.to_owned(),
                end: d.get("end").and_then(Value::as_str).map(str::to_owned),
            })
        }
        _ => None,
    }
}

/// The text of a block's `rich_text`, with the styles Markdown can hold.
/// Other mentions become their text (a link mention its link).
fn runs_of(v: Option<&Value>) -> Vec<Run> {
    let Some(items) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| {
            let a = item.get("annotations");
            let flag = |k: &str| a.and_then(|a| a.get(k)).and_then(Value::as_bool) == Some(true);
            let color = a
                .and_then(|a| a.get("color"))
                .and_then(Value::as_str)
                .filter(|c| *c != "default")
                .and_then(notion_color);
            let mention = mention_of(item);
            let equation = item.get("type").and_then(Value::as_str) == Some("equation");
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
                .filter(|l| !l.is_empty() && mention.is_none() && !equation)
                .map(str::to_owned);
            let text = match &mention {
                Some(Mention::Date { start, end }) => Mention::date_text(start, end.as_deref()),
                _ if equation => item
                    .get("equation")
                    .and_then(|e| e.get("expression"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                _ => item
                    .get("plain_text")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        item.get("text")
                            .and_then(|t| t.get("content"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or_default()
                    .to_owned(),
            };
            Run {
                text,
                style: Style {
                    bold: flag("bold"),
                    italic: flag("italic"),
                    strike: flag("strikethrough"),
                    underline: flag("underline"),
                    code: flag("code"),
                    color,
                    link,
                    equation,
                    mention,
                },
            }
        })
        .collect()
}

/// A block Markdown can hold as a node, or why it cannot.
fn node_of(block: &Block, children: Vec<Node>) -> Result<Node, String> {
    let body = block.rest.get(&block.kind).unwrap_or(&Value::Null);
    let mut text = body.get("rich_text");
    let kind = match block.kind.as_str() {
        "paragraph" => Kind::Paragraph,
        "heading_1" | "heading_2" | "heading_3" => {
            let level = block.kind[8..].parse().unwrap_or(1);
            if body.get("is_toggleable").and_then(Value::as_bool) == Some(true) {
                Kind::ToggleHeading(level)
            } else {
                Kind::Heading(level)
            }
        }
        "bulleted_list_item" => Kind::Bulleted,
        "numbered_list_item" => Kind::Numbered,
        "to_do" => Kind::ToDo {
            checked: body.get("checked").and_then(Value::as_bool) == Some(true),
        },
        "toggle" => Kind::Toggle,
        "quote" => Kind::Quote,
        "callout" => {
            let icon = body.get("icon").filter(|i| !i.is_null());
            let icon = match icon {
                None => None,
                Some(i) if i.get("type").and_then(Value::as_str) == Some("emoji") => {
                    i.get("emoji").and_then(Value::as_str).map(str::to_owned)
                }
                Some(_) => return Err("a callout with a custom icon".into()),
            };
            Kind::Callout { icon }
        }
        "code" => Kind::Code {
            language: body
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("plain text")
                .to_owned(),
        },
        "equation" => {
            let expression = body
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let run = Run {
                text: expression.to_owned(),
                style: Style::default(),
            };
            return Ok(Node::new(Kind::Equation, vec![run], children));
        }
        "divider" => Kind::Divider,
        "table_of_contents" => Kind::TableOfContents,
        "table" => Kind::Table {
            header_row: body.get("has_column_header").and_then(Value::as_bool) == Some(true),
            header_col: body.get("has_row_header").and_then(Value::as_bool) == Some(true),
        },
        "table_row" => {
            let cells = body
                .get("cells")
                .and_then(Value::as_array)
                .map(|cells| cells.iter().map(|c| runs_of(Some(c))).collect())
                .unwrap_or_default();
            Kind::TableRow { cells }
        }
        other => match Media::from_name(other) {
            Some(media) => {
                let url = if media.is_file() {
                    if body.get("type").and_then(Value::as_str) != Some("external") {
                        return Err(format!("an uploaded {}", describe_media(media)));
                    }
                    body.get("external").and_then(|e| e.get("url"))
                } else {
                    body.get("url")
                };
                let url = url.and_then(Value::as_str).unwrap_or_default().to_owned();
                if url.is_empty() {
                    return Err(format!("an empty {}", describe_media(media)));
                }
                text = body.get("caption");
                Kind::Media { media, url }
            }
            None => return Err(describe(other)),
        },
    };
    if !children.is_empty() && !kind.holds_children() {
        return Err(format!(
            "blocks nested under a {}",
            kind.block_type().replace('_', " ")
        ));
    }
    if matches!(kind, Kind::Table { .. })
        && children
            .iter()
            .any(|c| !matches!(c.kind, Kind::TableRow { .. }))
    {
        return Err("a table with blocks other than rows".into());
    }
    Ok(Node::new(kind, runs_of(text), children))
}

fn describe_media(media: Media) -> &'static str {
    match media {
        Media::Pdf => "PDF",
        Media::Audio => "audio file",
        m => m.name(),
    }
}

fn describe(kind: &str) -> String {
    match kind {
        "child_page" => "a sub-page".into(),
        "child_database" => "a database".into(),
        "column_list" | "column" => "columns".into(),
        "synced_block" => "a synced block".into(),
        "link_to_page" => "a link to a page".into(),
        "link_preview" => "a link preview".into(),
        "breadcrumb" => "a breadcrumb".into(),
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
                return Ok(Err(format!("blocks nested more than {MAX_DEPTH} levels")));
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
            Kind::TableOfContents => out.push("<table-of-contents />".into()),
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
            Kind::Equation => {
                out.push("$$".into());
                if !n.text.is_empty() {
                    out.extend(n.plain().split('\n').map(str::to_owned));
                }
                out.push("$$".into());
            }
            Kind::Toggle | Kind::ToggleHeading(_) | Kind::Callout { .. } => {
                let (open, close) = match &n.kind {
                    Kind::ToggleHeading(l) => (format!("<toggle heading=\"h{l}\">"), "</toggle>"),
                    Kind::Callout { icon: Some(i) } => (
                        format!("<callout icon=\"{}\">", attr_value(i)),
                        "</callout>",
                    ),
                    Kind::Callout { icon: None } => ("<callout>".into(), "</callout>"),
                    _ => ("<toggle>".into(), "</toggle>"),
                };
                out.push(open);
                if !n.text.is_empty() {
                    out.extend(inline(&n.text).split('\n').map(escape_line_start));
                }
                if !n.children.is_empty() {
                    out.push(String::new());
                    out.extend(lines(&n.children));
                }
                out.push(close.into());
            }
            Kind::Media { media, url } => {
                let caption = inline(&n.text);
                if *media == Media::Image {
                    out.push(format!("![{caption}]({})", url_text(url)));
                } else {
                    let tag = media.name();
                    out.push(format!(
                        "<{tag} source=\"{}\">{caption}</{tag}>",
                        attr_value(url)
                    ));
                }
            }
            Kind::Table {
                header_row,
                header_col,
            } => out.extend(table_lines(n, *header_row, *header_col)),
            Kind::TableRow { .. } => {}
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

/// A table's rows: a pipe table when only the first row is a header,
/// otherwise the `<table>` form, which can say so.
fn table_lines(n: &Node, header_row: bool, header_col: bool) -> Vec<String> {
    let rows: Vec<&Vec<Vec<Run>>> = n
        .children
        .iter()
        .filter_map(|r| match &r.kind {
            Kind::TableRow { cells } => Some(cells),
            _ => None,
        })
        .collect();
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
    let cell = |row: &Vec<Vec<Run>>, i: usize, extra: &[char]| {
        row.get(i)
            .map(|c| inline_escaping(c, extra))
            .unwrap_or_default()
    };
    if header_row && !header_col && !rows.is_empty() {
        let line = |row: &Vec<Vec<Run>>| {
            let mut s = String::from("|");
            for i in 0..width {
                let c = cell(row, i, &['|']);
                if c.is_empty() {
                    s.push_str("  |");
                } else {
                    let _ = write!(s, " {c} |");
                }
            }
            s
        };
        let mut out = vec![line(rows[0]), format!("|{}", " --- |".repeat(width))];
        out.extend(rows[1..].iter().map(|r| line(r)));
        return out;
    }
    let mut out = vec![format!(
        "<table header-row=\"{header_row}\" header-column=\"{header_col}\">"
    )];
    for row in &rows {
        let mut s = String::from("<tr>");
        for i in 0..width {
            let _ = write!(s, "<td>{}</td>", cell(row, i, &['<']));
        }
        s.push_str("</tr>");
        out.push(s);
    }
    out.push("</table>".into());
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
    if line.starts_with(['#', '>', '-', '+', '|'])
        || line.starts_with("$$")
        || is_divider(line)
        || is_block_tag(line)
    {
        return format!("\\{line}");
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && line[digits..].starts_with(['.', ')']) {
        return format!("{}\\{}", &line[..digits], &line[digits..]);
    }
    line.to_owned()
}

/// A value inside `"…"` in a tag.
fn attr_value(s: &str) -> String {
    s.replace('"', "%22").replace('\n', " ")
}

/// A URL inside `(…)`.
fn url_text(url: &str) -> String {
    url.replace(' ', "%20").replace(')', "%29")
}

fn escape(text: &str, extra: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '`' | '[' | ']' | '~') || extra.contains(&c) {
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
    inline_escaping(runs, &[])
}

/// Runs as inline Markdown, escaping `extra` too. `<` and `$` are escaped
/// only when the text would otherwise read back as a tag or an equation.
fn inline_escaping(runs: &[Run], extra: &[char]) -> String {
    let out = inline_with(runs, extra);
    if parse_inline(&out) == runs {
        return out;
    }
    let mut all = extra.to_vec();
    all.extend(['<', '$']);
    inline_with(runs, &all)
}

fn inline_with(runs: &[Run], extra: &[char]) -> String {
    let mut out = String::new();
    for r in runs {
        let s = &r.style;
        if let Some(c) = &s.color {
            let c = c
                .strip_suffix("_background")
                .map_or(c.clone(), |b| format!("{b}_bg"));
            let _ = write!(out, "<span color=\"{c}\">");
        }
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
        if s.underline {
            out.push_str("<u>");
        }
        match &s.mention {
            Some(Mention::Date { start, end }) => {
                let _ = write!(out, "<date start=\"{}\"", attr_value(start));
                if let Some(e) = end {
                    let _ = write!(out, " end=\"{}\"", attr_value(e));
                }
                out.push_str(" />");
            }
            Some(m) => {
                let (url, ty) = match m {
                    Mention::User(id) => (format!("user://{id}"), ""),
                    Mention::Database(id) => {
                        (format!("https://www.notion.so/{id}"), " type=\"database\"")
                    }
                    Mention::Page(id) => (format!("https://www.notion.so/{id}"), ""),
                    Mention::Date { .. } => unreachable!("dates are written above"),
                };
                let _ = write!(
                    out,
                    "<mention url=\"{url}\"{ty}>{}</mention>",
                    escape(&r.text, &['<'])
                );
            }
            None if s.equation => {
                let _ = write!(out, "${}$", r.text);
            }
            None if s.code => out.push_str(&code_span(&r.text)),
            None => out.push_str(&escape(&r.text, extra)),
        }
        if s.underline {
            out.push_str("</u>");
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
            let _ = write!(out, "]({})", url_text(url));
        }
        if s.color.is_some() {
            out.push_str("</span>");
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

fn closes_fence(t: &str, (c, n): (char, usize)) -> bool {
    t.len() >= n && t.chars().all(|x| x == c)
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

/// Tags that make blocks; a paragraph line starting with one is escaped.
const BLOCK_TAGS: &[&str] = &[
    "toggle",
    "callout",
    "table",
    "table-of-contents",
    "image",
    "video",
    "audio",
    "pdf",
    "file",
    "bookmark",
    "embed",
];

/// The tag a line starts with (`<name …` or `</name`), if it is a block tag.
fn is_block_tag(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    BLOCK_TAGS.contains(&name.as_str())
}

/// An opening tag alone on a line: its name and attributes.
fn open_tag(t: &str) -> Option<(&str, &str)> {
    let inner = t.strip_prefix('<')?.strip_suffix('>')?;
    if inner.starts_with('/') || inner.ends_with('/') || inner.contains(['<', '>']) {
        return None;
    }
    let end = inner.find(' ').unwrap_or(inner.len());
    Some((&inner[..end], &inner[end..]))
}

/// The value of attribute `key` in ` key="value"` attributes.
fn attr(attrs: &str, key: &str) -> Option<String> {
    let start = attrs.find(&format!(" {key}=\""))? + key.len() + 3;
    let len = attrs[start..].find('"')?;
    Some(attrs[start..start + len].replace("%22", "\""))
}

/// A container's opening tag: `<toggle>`, `<toggle heading="h2">`,
/// `<callout icon="💡">`.
fn container_open(t: &str) -> Option<Kind> {
    let (name, attrs) = open_tag(t)?;
    match name {
        "toggle" => match attr(attrs, "heading") {
            Some(h) => {
                let level: u8 = h.strip_prefix('h')?.parse().ok()?;
                (1..=6)
                    .contains(&level)
                    .then(|| Kind::ToggleHeading(level.min(3)))
            }
            None => Some(Kind::Toggle),
        },
        "callout" => Some(Kind::Callout {
            icon: attr(attrs, "icon").filter(|i| !i.is_empty()),
        }),
        _ => None,
    }
}

fn is_container_close(t: &str) -> bool {
    matches!(t, "</toggle>" | "</callout>")
}

/// The lines inside the container or table opened at line `start`, and
/// the line after its closing tag.
fn inner_lines(lines: &[String], start: usize, indent: usize, table: bool) -> (Vec<String>, usize) {
    let mut depth = 1;
    let mut fence = None;
    let mut inner = Vec::new();
    let mut i = start + 1;
    while i < lines.len() {
        let t = lines[i].trim();
        if let Some(f) = fence {
            if closes_fence(t, f) {
                fence = None;
            }
        } else if let Some(f) = fence_of(t) {
            fence = Some(f);
        } else if table {
            if t == "</table>" {
                return (inner, i + 1);
            }
        } else if container_open(t).is_some() {
            depth += 1;
        } else if is_container_close(t) {
            depth -= 1;
            if depth == 0 {
                return (inner, i + 1);
            }
        }
        inner.push(dedent(&lines[i], indent));
        i += 1;
    }
    (inner, i)
}

/// A one-line media block: `![caption](url)` or `<video source="url">caption</video>`.
fn media_line(t: &str) -> Option<(Media, String, Vec<Run>)> {
    if t.starts_with("![") {
        let chars: Vec<char> = t.chars().collect();
        let (text_end, url, skip) = link_at(&chars, 1)?;
        if skip != chars.len() {
            return None;
        }
        let caption: String = chars[2..text_end].iter().collect();
        return Some((Media::Image, url, parse_inline(&caption)));
    }
    let rest = t.strip_prefix('<')?;
    let name_len = rest.find([' ', '>', '/']).unwrap_or(rest.len());
    let media = Media::from_name(&rest[..name_len])?;
    let close = unescaped_find(rest, ">")?;
    let head = &rest[name_len..close];
    let (attrs, caption) = if let Some(attrs) = head.strip_suffix('/') {
        if close + 1 != rest.len() {
            return None;
        }
        (attrs, "")
    } else {
        let caption = rest[close + 1..].strip_suffix(&format!("</{}>", media.name()))?;
        (head, caption)
    };
    let url = attr(attrs, "source").or_else(|| attr(attrs, "url"))?;
    Some((media, url, parse_inline(caption)))
}

fn is_pipe_separator(t: &str) -> bool {
    t.starts_with('|') && t.contains('-') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// A pipe table row's cells, split at unescaped `|` outside code spans.
fn pipe_cells(t: &str) -> Vec<Vec<Run>> {
    let chars: Vec<char> = t.trim().chars().collect();
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = usize::from(chars.first() == Some(&'|'));
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                cur.push(chars[i]);
                cur.push(chars[i + 1]);
                i += 2;
            }
            '`' => {
                let n = chars[i..].iter().take_while(|x| **x == '`').count();
                let end = code_close(&chars, i + n, n).map_or(i + n, |(_, e)| e + n);
                cur.extend(&chars[i..end]);
                i = end;
            }
            '|' => {
                cells.push(std::mem::take(&mut cur));
                i += 1;
            }
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    if !cur.trim().is_empty() {
        cells.push(cur);
    }
    cells.iter().map(|c| parse_inline(c.trim())).collect()
}

/// A `<tr>` line's cells.
fn html_cells(t: &str) -> Option<Vec<Vec<Run>>> {
    let mut rest = t.strip_prefix("<tr>")?.strip_suffix("</tr>")?.trim();
    let mut cells = Vec::new();
    while !rest.is_empty() {
        let (open, close) = if rest.starts_with("<td>") {
            ("<td>", "</td>")
        } else {
            ("<th>", "</th>")
        };
        rest = rest.strip_prefix(open)?;
        let end = find_outside_code(rest, close)?;
        cells.push(parse_inline(rest[..end].trim()));
        rest = rest[end + close.len()..].trim_start();
    }
    Some(cells)
}

/// The first unescaped `pat` in `s` outside code spans.
fn find_outside_code(s: &str, pat: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let plain: Vec<char> = chars.iter().map(|(_, c)| *c).collect();
    let mut i = 0;
    while i < chars.len() {
        match plain[i] {
            '\\' => i += 2,
            '`' => {
                let n = plain[i..].iter().take_while(|x| **x == '`').count();
                i = code_close(&plain, i + n, n).map_or(i + n, |(_, end)| end + n);
            }
            _ if s[chars[i].0..].starts_with(pat) => return Some(chars[i].0),
            _ => i += 1,
        }
    }
    None
}

/// A table node; rows are padded to the widest.
fn table_node(header_row: bool, header_col: bool, rows: Vec<Vec<Vec<Run>>>) -> Node {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let rows = rows
        .into_iter()
        .map(|mut cells| {
            cells.resize(width, Vec::new());
            Node::new(Kind::TableRow { cells }, Vec::new(), Vec::new())
        })
        .collect();
    Node::new(
        Kind::Table {
            header_row,
            header_col,
        },
        Vec::new(),
        rows,
    )
}

fn starts_block(t: &str) -> bool {
    fence_of(t).is_some()
        || is_divider(t)
        || heading(t).is_some()
        || t.starts_with(['>', '|'])
        || t == "$$"
        || is_block_tag(t)
        || media_line(t).is_some()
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
                if closes_fence(l, (c, n)) {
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
        if t == "$$" {
            let mut expr = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = lines[i].trim();
                i += 1;
                if l == "$$" {
                    break;
                }
                expr.push(dedent(&lines[i - 1], indent));
            }
            let text = vec![Run {
                text: expr.join("\n"),
                style: Style::default(),
            }];
            out.push(Node::new(Kind::Equation, text, Vec::new()));
            continue;
        }
        if is_divider(t) {
            out.push(Node::new(Kind::Divider, Vec::new(), Vec::new()));
            i += 1;
            continue;
        }
        if t == "<table-of-contents />" || t == "<table-of-contents/>" {
            out.push(Node::new(Kind::TableOfContents, Vec::new(), Vec::new()));
            i += 1;
            continue;
        }
        if let Some(kind) = container_open(t) {
            let (inner, next) = inner_lines(lines, i, indent, false);
            i = next;
            let title_end = inner
                .iter()
                .position(|l| l.trim().is_empty())
                .unwrap_or(inner.len());
            let title: Vec<&str> = inner[..title_end].iter().map(|l| l.trim()).collect();
            out.push(Node::new(
                kind,
                parse_inline(&title.join("\n")),
                parse_lines(&inner[title_end..]),
            ));
            continue;
        }
        if let Some(("table", attrs)) = open_tag(t) {
            let (inner, next) = inner_lines(lines, i, indent, true);
            i = next;
            let rows = inner.iter().filter_map(|l| html_cells(l.trim())).collect();
            out.push(table_node(
                attr(attrs, "header-row").as_deref() == Some("true"),
                attr(attrs, "header-column").as_deref() == Some("true"),
                rows,
            ));
            continue;
        }
        if t.starts_with('|')
            && lines
                .get(i + 1)
                .is_some_and(|l| is_pipe_separator(l.trim()))
        {
            let mut rows = vec![pipe_cells(t)];
            i += 2;
            while i < lines.len() && lines[i].trim().starts_with('|') {
                rows.push(pipe_cells(&lines[i]));
                i += 1;
            }
            out.push(table_node(true, false, rows));
            continue;
        }
        if let Some((media, url, caption)) = media_line(t) {
            out.push(Node::new(Kind::Media { media, url }, caption, Vec::new()));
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

/// A mention or date tag at the start of `s`: its run and its length in chars.
fn mention_at(s: &str, style: &Style) -> Option<(Run, usize)> {
    if s.starts_with("<date ") {
        let end = s.find("/>")?;
        let attrs = &s[5..end];
        let start = attr(attrs, "start")?;
        let finish = attr(attrs, "end");
        let text = Mention::date_text(&start, finish.as_deref());
        let mention = Mention::Date { start, end: finish };
        let run = Run {
            text,
            style: Style {
                mention: Some(mention),
                ..style.clone()
            },
        };
        return Some((run, s[..end + 2].chars().count()));
    }
    let rest = s.strip_prefix("<mention ")?;
    let head_end = rest.find('>')?;
    let (attrs, label, len) = if let Some(attrs) = rest[..head_end].strip_suffix('/') {
        (attrs, None, 9 + head_end + 1)
    } else {
        let body = &rest[head_end + 1..];
        let close = unescaped_find(body, "</mention>")?;
        (
            &rest[..head_end],
            Some(&body[..close]),
            9 + head_end + 1 + close + "</mention>".len(),
        )
    };
    let attrs = format!(" {}", attrs.trim());
    let url = attr(&attrs, "url")?;
    let mention = if let Some(id) = url.strip_prefix("user://") {
        Mention::User(plain_id(id))
    } else {
        let tail = url.split(['?', '#']).next().unwrap_or("");
        let id = plain_id(tail.rsplit(['/', '-']).next().unwrap_or(""));
        if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        if attr(&attrs, "type").as_deref() == Some("database") {
            Mention::Database(id)
        } else {
            Mention::Page(id)
        }
    };
    let text = match label {
        Some(l) => parse_inline(l).into_iter().map(|r| r.text).collect(),
        None => String::new(),
    };
    let text = if text.is_empty() {
        match mention {
            Mention::User(_) => "@".to_owned(),
            _ => "Untitled".to_owned(),
        }
    } else {
        text
    };
    let run = Run {
        text,
        style: Style {
            mention: Some(mention),
            ..style.clone()
        },
    };
    Some((run, s[..len].chars().count()))
}

/// The closing `$` of an inline equation opened at `i`: the opening one
/// is followed by a non-space and the closing one follows a non-space (so
/// `$5 and $10` stays text). Text that would still read as an equation is
/// written with `\$`.
fn math_close(chars: &[char], i: usize) -> Option<usize> {
    let next = *chars.get(i + 1)?;
    if next.is_whitespace() || next == '$' {
        return None;
    }
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '$' => {
                if !chars[j - 1].is_whitespace() {
                    return Some(j);
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    None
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
        if c == '<' {
            let rest: String = chars[i..].iter().collect();
            if let Some((run, len)) = mention_at(&rest, &style) {
                out.push(run);
                i += len;
                continue;
            }
            if rest.starts_with("<u>") && !style.underline && rest_has(i + 3, "</u>") {
                style.underline = true;
                i += 3;
                continue;
            }
            if rest.starts_with("</u>") && style.underline {
                style.underline = false;
                i += 4;
                continue;
            }
            if style.color.is_none()
                && let Some(after) = rest.strip_prefix("<span color=\"")
                && let Some(q) = after.find("\">")
                && let Some(color) = notion_color(&after[..q])
            {
                let len = 13 + after[..q].chars().count() + 2;
                if rest_has(i + len, "</span>") {
                    style.color = Some(color);
                    i += len;
                    continue;
                }
            }
            if rest.starts_with("</span>") && style.color.is_some() {
                style.color = None;
                i += 7;
                continue;
            }
        }
        if c == '$'
            && let Some(end) = math_close(&chars, i)
        {
            let expr: String = chars[i + 1..end].iter().collect();
            out.push(Run {
                text: expr,
                style: Style {
                    equation: true,
                    ..style.clone()
                },
            });
            i = end + 1;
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
                push_str(&mut out, &code, &s);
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
        let s = &r.style;
        let annotations = json!({
            "bold": s.bold,
            "italic": s.italic,
            "strikethrough": s.strike,
            "underline": s.underline,
            "code": s.code,
            "color": s.color.as_deref().unwrap_or("default"),
        });
        if s.equation {
            items.push(json!({
                "type": "equation",
                "equation": { "expression": r.text },
                "annotations": annotations,
            }));
            continue;
        }
        if let Some(m) = &s.mention {
            let mention = match m {
                Mention::Page(id) => json!({ "type": "page", "page": { "id": id } }),
                Mention::Database(id) => json!({ "type": "database", "database": { "id": id } }),
                Mention::User(id) => json!({ "type": "user", "user": { "id": id } }),
                Mention::Date { start, end } => {
                    json!({ "type": "date", "date": { "start": start, "end": end } })
                }
            };
            items
                .push(json!({ "type": "mention", "mention": mention, "annotations": annotations }));
            continue;
        }
        let chars: Vec<char> = r.text.chars().collect();
        for chunk in chars.chunks(MAX_TEXT) {
            let link = s
                .link
                .as_deref()
                .filter(|u| can_link(u) && u.len() <= MAX_TEXT)
                .map(|u| json!({ "url": u }));
            items.push(json!({
                "type": "text",
                "text": { "content": chunk.iter().collect::<String>(), "link": link },
                "annotations": annotations,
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
        Kind::Divider | Kind::TableOfContents => json!({}),
        Kind::ToDo { checked } => json!({ "rich_text": rich_text(&n.text), "checked": checked }),
        Kind::Code { language } => json!({ "rich_text": rich_text(&n.text), "language": language }),
        Kind::ToggleHeading(_) => json!({ "rich_text": rich_text(&n.text), "is_toggleable": true }),
        Kind::Callout { icon } => {
            let mut b = json!({ "rich_text": rich_text(&n.text) });
            if let Some(i) = icon {
                b["icon"] = json!({ "type": "emoji", "emoji": i });
            }
            b
        }
        Kind::Equation => json!({ "expression": n.plain() }),
        Kind::Media { media, url } if media.is_file() => json!({
            "type": "external", "external": { "url": url }, "caption": rich_text(&n.text),
        }),
        Kind::Media { url, .. } => json!({ "url": url, "caption": rich_text(&n.text) }),
        Kind::Table {
            header_row,
            header_col,
        } => json!({ "has_column_header": header_row, "has_row_header": header_col }),
        Kind::TableRow { cells } => {
            json!({ "cells": cells.iter().map(|c| rich_text(c)).collect::<Vec<_>>() })
        }
        _ => json!({ "rich_text": rich_text(&n.text) }),
    }
}

/// A node as a Notion block to create, with its children.
pub fn block_json(n: &Node) -> Value {
    let ty = n.kind.block_type();
    let mut body = block_body(n);
    if let Kind::Table { .. } = n.kind {
        let width = n
            .children
            .iter()
            .map(|r| match &r.kind {
                Kind::TableRow { cells } => cells.len(),
                _ => 0,
            })
            .max()
            .unwrap_or(0)
            .max(1);
        body["table_width"] = json!(width);
    }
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
/// so Notion takes them in one request. A table keeps its rows.
pub fn limit_depth(nodes: Vec<Node>, max: usize) -> Vec<Node> {
    fn go(nodes: Vec<Node>, level: usize, max: usize) -> Vec<Node> {
        let mut out = Vec::new();
        for mut n in nodes {
            if matches!(n.kind, Kind::Table { .. }) {
                out.push(n);
                continue;
            }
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
            "**Hi **[Page](https://www.notion.so/abc)<span color=\"red\"><u> there</u></span>\n"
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
        assert_eq!(
            node_of(&image, Vec::new()).unwrap_err(),
            "an uploaded image"
        );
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

    #[test]
    fn notion_blocks_round_trip() {
        round_trip(
            "<toggle>\nDetails *here*\n\n- a\n- b\n\n<callout icon=\"💡\">\nNested\n</callout>\n</toggle>\n",
        );
        round_trip("<toggle heading=\"h2\">\nSection\n\nInside\n</toggle>\n");
        round_trip("<callout>\nNo icon\n</callout>\n");
        round_trip("<toggle>\nOnly a title\n</toggle>\n\n<toggle>\n\nNo title\n</toggle>\n");
        round_trip("- item\n\n  <toggle>\n  Inside a list\n\n  - child\n  </toggle>\n- next\n");
        round_trip("$$\nE = mc^2\n$$\n\n<table-of-contents />\n");
        round_trip(
            "![A *cat*](https://e.x/cat%20one.png)\n\n<bookmark source=\"https://e.x\">Site</bookmark>\n\n<video source=\"https://e.x/v.mp4\"></video>\n",
        );
        round_trip("| a | b \\| c |\n| --- | --- |\n| `x|y` |  |\n");
        round_trip(
            "<table header-row=\"false\" header-column=\"true\">\n<tr><td>a</td><td>**b**</td></tr>\n<tr><td>\\<td></td><td></td></tr>\n</table>\n",
        );
        let n = parse("<toggle>\nT\n\n```\n</toggle>\n```\n</toggle>\nafter\n");
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].children[0].plain(), "</toggle>");
        let t = parse("| h1 | h2 |\n|---|---|\n| only |\n");
        assert_eq!(
            t[0].kind,
            Kind::Table {
                header_row: true,
                header_col: false
            }
        );
        assert!(matches!(&t[0].children[1].kind, Kind::TableRow { cells } if cells.len() == 2));
    }

    #[test]
    fn rich_inline_round_trips() {
        for md in [
            "<u>under</u> and <span color=\"red_bg\">bg</span> and <span color=\"blue\">**both**</span>",
            "math $x^2 + 1$ inline, but $5 and $10 stay text",
            "see <mention url=\"https://www.notion.so/0123456789abcdef0123456789abcdef\">Plan</mention> now",
            "ask <mention url=\"user://0123456789abcdef0123456789abcdef\">@Ana</mention>",
            "on <date start=\"2026-11-11\" /> to <date start=\"2026-11-12\" end=\"2026-11-14\" />",
            "literal \\<u> and \\$x$ and <not a tag>",
        ] {
            round_trip(md);
        }
        let runs = parse_inline("<span color=\"red_bg\">x</span> $y$");
        assert_eq!(runs[0].style.color.as_deref(), Some("red_background"));
        assert!(runs[2].style.equation);
        // Text that would read as a tag or an equation is escaped.
        let n = Node::new(
            Kind::Paragraph,
            vec![Run {
                text: "a <u>b</u> $c$".into(),
                style: Style::default(),
            }],
            Vec::new(),
        );
        assert_eq!(parse(&render(std::slice::from_ref(&n))), vec![n]);
        // Unknown colours are text.
        assert_eq!(parse_inline("<span color=\"teal\">x</span>").len(), 1);
    }

    #[test]
    fn notion_rich_blocks_read_and_write() {
        let block = |v: Value| -> Block { serde_json::from_value(v).unwrap() };
        let callout = block(json!({
            "id": "c", "type": "callout", "has_children": false,
            "callout": { "rich_text": [
                { "type": "mention", "plain_text": "Nov 11, 2026", "mention": { "type": "date", "date": { "start": "2026-11-11", "end": null } } },
                { "type": "text", "plain_text": " with " },
                { "type": "equation", "plain_text": "x", "equation": { "expression": "x" } },
                { "type": "mention", "plain_text": "@Ana", "mention": { "type": "user", "user": { "id": "01234567-89ab-cdef-0123-456789abcdef" } } }
            ], "icon": { "type": "emoji", "emoji": "💡" }, "color": "gray_background" }
        }));
        let n = node_of(&callout, Vec::new()).unwrap();
        let md = render(std::slice::from_ref(&n));
        assert_eq!(
            md,
            "<callout icon=\"💡\">\n<date start=\"2026-11-11\" /> with $x$<mention url=\"user://0123456789abcdef0123456789abcdef\">@Ana</mention>\n</callout>\n"
        );
        assert_eq!(parse(&md), vec![n.clone()]);
        let json = block_json(&n);
        assert_eq!(json["callout"]["icon"]["emoji"], "💡");
        assert_eq!(
            json["callout"]["rich_text"][0]["mention"]["date"]["start"],
            "2026-11-11"
        );
        assert_eq!(
            json["callout"]["rich_text"][2]["equation"]["expression"],
            "x"
        );
        assert_eq!(
            json["callout"]["rich_text"][3]["mention"]["user"]["id"],
            "0123456789abcdef0123456789abcdef"
        );

        let heading = block(json!({
            "id": "h", "type": "heading_2", "has_children": true,
            "heading_2": { "rich_text": [{ "type": "text", "plain_text": "H" }], "is_toggleable": true }
        }));
        let child = node_of(
            &block(
                json!({ "id": "p", "type": "paragraph", "has_children": false,
                "paragraph": { "rich_text": [{ "type": "text", "plain_text": "in" }] } }),
            ),
            Vec::new(),
        )
        .unwrap();
        let h = node_of(&heading, vec![child]).unwrap();
        assert_eq!(
            render(std::slice::from_ref(&h)),
            "<toggle heading=\"h2\">\nH\n\nin\n</toggle>\n"
        );
        assert_eq!(block_json(&h)["heading_2"]["is_toggleable"], true);

        let image = block(json!({
            "id": "i", "type": "image", "has_children": false,
            "image": { "type": "external", "external": { "url": "https://e.x/a.png" }, "caption": [] }
        }));
        let img = node_of(&image, Vec::new()).unwrap();
        assert_eq!(
            render(std::slice::from_ref(&img)),
            "![](https://e.x/a.png)\n"
        );
        assert_eq!(
            block_json(&img)["image"]["external"]["url"],
            "https://e.x/a.png"
        );

        let table = parse("| a | b |\n| --- | --- |\n| c | d |\n");
        let json = block_json(&table[0]);
        assert_eq!(json["table"]["table_width"], 2);
        assert_eq!(json["table"]["has_column_header"], true);
        assert_eq!(
            json["table"]["children"][1]["table_row"]["cells"][1][0]["text"]["content"],
            "d"
        );
        // A table keeps its rows however deep it is.
        let deep = limit_depth(parse("- a\n  - b\n\n    | x |\n    | --- |\n"), 2);
        assert!(
            deep[0]
                .children
                .iter()
                .any(|n| matches!(n.kind, Kind::Table { .. }) && n.children.len() == 1)
        );

        let custom = block(json!({
            "id": "c2", "type": "callout", "has_children": false,
            "callout": { "rich_text": [], "icon": { "type": "external", "external": { "url": "https://e.x/i.png" } } }
        }));
        assert!(node_of(&custom, Vec::new()).is_err());
    }

    #[test]
    fn review_round_trips() {
        let run = |text: &str, style: Style| Run {
            text: text.into(),
            style,
        };
        // Code in a cell of a headerless table keeps its row.
        let code = Style {
            code: true,
            ..Style::default()
        };
        let table = table_node(false, false, vec![vec![vec![run("</td>", code)]]]);
        let md = render(std::slice::from_ref(&table));
        assert_eq!(parse(&md), vec![table], "{md}");
        // An equation right before a digit stays an equation.
        let eq = Style {
            equation: true,
            ..Style::default()
        };
        let p = Node::new(
            Kind::Paragraph,
            vec![run("x", eq.clone()), run("2", Style::default())],
            Vec::new(),
        );
        let md = render(std::slice::from_ref(&p));
        assert_eq!(parse(&md), vec![p], "{md}");
        // Equal mentions or equations side by side stay two.
        let date = Style {
            mention: Some(Mention::Date {
                start: "2026-11-11".into(),
                end: None,
            }),
            ..Style::default()
        };
        let p = Node::new(
            Kind::Paragraph,
            vec![
                run("2026-11-11", date.clone()),
                run("2026-11-11", date),
                run("a", eq.clone()),
                run("a", eq),
            ],
            Vec::new(),
        );
        assert_eq!(p.text.len(), 4);
        let md = render(std::slice::from_ref(&p));
        assert_eq!(parse(&md), vec![p], "{md}");
        // Text that looks like money next to digits still reads as text.
        round_trip("costs $5,$10 total\n");
        // A backslash before a pipe in a cell keeps the column count.
        round_trip("| a\\\\\\|b | c |\n| --- | --- |\n");
        let t = parse("| a\\\\\\|b | c |\n| --- | --- |\n");
        assert!(matches!(&t[0].children[0].kind, Kind::TableRow { cells } if cells.len() == 2));
    }
}
