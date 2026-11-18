//! A page's content as Markdown, for the knowledge base (ADR 0040).
//!
//! Two renderers, with the same output contract ([`Rendered`]):
//!
//! - [`render_markdown_endpoint`]: one request to Notion's page-as-Markdown
//!   endpoint. Its `<page>` / `<database>` tags become links and are
//!   reported as [`Rendered::children`]; `<unknown>` tags are dropped.
//! - [`render_page`]: block by block. Children are fetched recursively up
//!   to [`RenderLimits::max_depth`], and a page stops rendering after
//!   [`RenderLimits::max_blocks`] blocks or [`RenderLimits::max_chars`]
//!   characters, so one huge page cannot exhaust memory. Unknown block
//!   types are skipped.
//!
//! Neither enters `child_page` or `child_database` blocks: they become a
//! title line and a [`ChildRef`], and the knowledge crawl decides whether
//! to follow them.

use std::future::Future;
use std::pin::Pin;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use crate::api::{Block, RichText};
use crate::client::{NotionClient, NotionError};
use crate::knowledge::notion_id;
use crate::schema::normalize_id;

/// Bump when the Markdown output changes, so stored renders are redone.
pub const RENDER_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy)]
pub struct RenderLimits {
    /// Levels of nested blocks below the page (1 = top-level blocks only).
    pub max_depth: usize,
    /// Blocks fetched in total, at every level.
    pub max_blocks: usize,
    /// Characters of Markdown; rendering stops once past it.
    pub max_chars: usize,
}

impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            max_depth: 5,
            max_blocks: 2_000,
            max_chars: 200_000,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rendered {
    pub markdown: String,
    /// Blocks fetched (0 from the Markdown endpoint).
    pub blocks: usize,
    /// A limit cut the page short.
    pub truncated: bool,
    /// Child pages and databases, in page order.
    pub children: Vec<ChildRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildKind {
    Page,
    Database,
}

/// A child page or database found in a page's content.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ChildRef {
    pub kind: ChildKind,
    /// The page or database id, normalized.
    pub id: String,
    #[serde(default)]
    pub title: String,
}

/// Where block children come from: the Notion client, or a fake in tests.
#[async_trait]
pub trait BlockSource: Send + Sync {
    /// The first `max` children of a block or page.
    async fn children(&self, block_id: &str, max: usize) -> Result<Vec<Block>, NotionError>;
}

#[async_trait]
impl BlockSource for NotionClient {
    async fn children(&self, block_id: &str, max: usize) -> Result<Vec<Block>, NotionError> {
        self.block_children_up_to(block_id, max).await
    }
}

/// Renders the blocks of page `page_id` as Markdown.
pub async fn render_page<S: BlockSource + ?Sized>(
    source: &S,
    page_id: &str,
    limits: RenderLimits,
) -> Result<Rendered, NotionError> {
    let mut r = Renderer {
        source,
        limits,
        out: Rendered::default(),
        last_tight: false,
        last_prefix: String::new(),
    };
    r.children(page_id, 1, "").await?;
    if r.out.markdown.chars().count() > limits.max_chars {
        r.out.markdown = r.out.markdown.chars().take(limits.max_chars).collect();
        r.out.truncated = true;
    }
    if !r.out.markdown.is_empty() {
        r.out.markdown.push('\n');
    }
    Ok(r.out)
}

/// Renders page `page_id` through Notion's Markdown endpoint (one
/// request). `limits.max_chars` still applies; the endpoint's own cut
/// (about 20,000 blocks) sets `truncated` too.
pub async fn render_markdown_endpoint(
    client: &NotionClient,
    page_id: &str,
    limits: RenderLimits,
) -> Result<Rendered, NotionError> {
    let md = client.retrieve_page_markdown(page_id).await?;
    let mut out = tidy_markdown(&md.markdown);
    out.truncated |= md.truncated;
    if out.markdown.chars().count() > limits.max_chars {
        out.markdown = out.markdown.chars().take(limits.max_chars).collect();
        out.truncated = true;
    }
    if !out.markdown.is_empty() && !out.markdown.ends_with('\n') {
        out.markdown.push('\n');
    }
    Ok(out)
}

/// Turns Notion's enhanced Markdown into plain Markdown for indexing:
/// `<page url="U">T</page>` and `<database url="U">T</database>` become
/// `Page: [T](U)` / `Database: [T](U)` lines and [`ChildRef`]s; `<unknown …/>`
/// tags (blocks the endpoint cannot render) are dropped. Other tags are
/// left as they are: they are rare and still searchable text.
pub fn tidy_markdown(md: &str) -> Rendered {
    let mut out = Rendered::default();
    let mut rest = md;
    let mut text = String::with_capacity(md.len());
    while let Some(i) = rest.find('<') {
        text.push_str(&rest[..i]);
        let tail = &rest[i..];
        let tag = ["page", "database", "unknown"].into_iter().find(|t| {
            tail[1..].starts_with(t)
                && tail[1 + t.len()..]
                    .starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/')
        });
        let Some(tag) = tag else {
            text.push('<');
            rest = &tail[1..];
            continue;
        };
        let Some(open_end) = tail.find('>') else {
            text.push_str(tail);
            rest = "";
            break;
        };
        let open = &tail[..=open_end];
        let attr_url = attribute(open, "url");
        let self_closing = open.ends_with("/>");
        let close = format!("</{tag}>");
        let (inner, after) = if self_closing {
            ("", &tail[open_end + 1..])
        } else {
            match tail[open_end + 1..].find(&close) {
                Some(j) => (
                    &tail[open_end + 1..open_end + 1 + j],
                    &tail[open_end + 1 + j + close.len()..],
                ),
                None => ("", &tail[open_end + 1..]),
            }
        };
        rest = after;
        if tag == "unknown" {
            continue;
        }
        let title = inner.trim();
        let kind = if tag == "page" {
            ChildKind::Page
        } else {
            ChildKind::Database
        };
        let label = if tag == "page" { "Page" } else { "Database" };
        match &attr_url {
            Some(u) => text.push_str(&format!("{label}: [{title}]({u})")),
            None => text.push_str(&format!("{label}: {title}")),
        }
        if let Some(id) = attr_url.as_deref().and_then(notion_id) {
            out.children.push(ChildRef {
                kind,
                id,
                title: title.to_owned(),
            });
        }
    }
    text.push_str(rest);
    // Dropped tags can leave runs of blank lines.
    let mut tidy = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        tidy.push_str(line.trim_end());
        tidy.push('\n');
    }
    out.markdown = tidy.trim().to_owned();
    out
}

/// The value of `name="…"` in an opening tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')? + start;
    let v = tag[start..end]
        .trim()
        .trim_start_matches("{{")
        .trim_end_matches("}}");
    (!v.is_empty()).then(|| v.to_owned())
}

struct Renderer<'a, S: ?Sized> {
    source: &'a S,
    limits: RenderLimits,
    out: Rendered,
    /// The last block written was a list item (no blank line before the next one).
    last_tight: bool,
    last_prefix: String,
}

type Step<'b> = Pin<Box<dyn Future<Output = Result<(), NotionError>> + Send + 'b>>;

/// What to do with a block's children after the block itself is written.
enum Children {
    Skip,
    /// Render them, each line prefixed with this indent.
    Render(String),
    /// They are table rows.
    Table(String),
}

impl<S: BlockSource + ?Sized> Renderer<'_, S> {
    fn too_long(&self) -> bool {
        self.out.markdown.len() >= self.limits.max_chars
    }

    fn full(&self) -> bool {
        self.out.blocks >= self.limits.max_blocks || self.too_long()
    }

    /// Fetches up to the remaining block budget, plus one to tell whether
    /// the budget cut the list short.
    async fn fetch(&mut self, id: &str) -> Result<Vec<Block>, NotionError> {
        let budget = self.limits.max_blocks - self.out.blocks;
        let mut blocks = self.source.children(id, budget + 1).await?;
        if blocks.len() > budget {
            blocks.truncate(budget);
            self.out.truncated = true;
        }
        self.out.blocks += blocks.len();
        Ok(blocks)
    }

    /// Renders the children of `id`, which sit at `depth` (1 = the page's own).
    fn children<'b>(&'b mut self, id: &'b str, depth: usize, indent: &'b str) -> Step<'b> {
        Box::pin(async move {
            if self.full() {
                self.out.truncated = true;
                return Ok(());
            }
            let blocks = self.fetch(id).await?;
            let mut number = 0;
            for block in &blocks {
                if self.too_long() {
                    self.out.truncated = true;
                    return Ok(());
                }
                number = if block.kind == "numbered_list_item" {
                    number + 1
                } else {
                    0
                };
                let next = self.block(block, indent, number);
                if !block.has_children || matches!(next, Children::Skip) {
                    continue;
                }
                if depth >= self.limits.max_depth {
                    self.out.truncated = true;
                    continue;
                }
                match next {
                    Children::Skip => {}
                    Children::Render(child_indent) => {
                        self.children(&block.id, depth + 1, &child_indent).await?;
                    }
                    Children::Table(indent) => {
                        let rows = self.fetch(&block.id).await?;
                        let table = table(&rows);
                        if !table.is_empty() {
                            self.write(&indent, &table, false);
                        }
                    }
                }
            }
            Ok(())
        })
    }

    /// Writes one block and says what to do with its children.
    fn block(&mut self, block: &Block, indent: &str, number: usize) -> Children {
        let body = block.rest.get(&block.kind).unwrap_or(&Value::Null);
        let text = || rich_text(body.get("rich_text"));
        let nested = format!("{indent}  ");
        match block.kind.as_str() {
            "paragraph" => {
                let t = text();
                if !t.trim().is_empty() {
                    self.write(indent, &t, false);
                }
                Children::Render(nested)
            }
            "heading_1" | "heading_2" | "heading_3" => {
                let level = block.kind[8..].parse::<usize>().unwrap_or(1);
                let t = text();
                if !t.trim().is_empty() {
                    let line = format!("{} {}", "#".repeat(level), one_line(&t));
                    self.write(indent, &line, false);
                }
                // Toggleable headings keep their content at the same level.
                Children::Render(indent.to_owned())
            }
            "bulleted_list_item" | "toggle" => {
                self.write(indent, &format!("- {}", text()), true);
                Children::Render(nested)
            }
            "numbered_list_item" => {
                self.write(indent, &format!("{number}. {}", text()), true);
                Children::Render(format!("{indent}   "))
            }
            "to_do" => {
                let checked = body.get("checked").and_then(Value::as_bool) == Some(true);
                let mark = if checked { "x" } else { " " };
                self.write(indent, &format!("- [{mark}] {}", text()), true);
                Children::Render(nested)
            }
            "quote" => {
                let quoted = format!("{indent}> ");
                self.write_in(indent, &quoted, &text(), false);
                Children::Render(quoted)
            }
            "callout" => {
                let icon = body
                    .get("icon")
                    .filter(|i| i.get("type").and_then(Value::as_str) == Some("emoji"))
                    .and_then(|i| i.get("emoji"))
                    .and_then(Value::as_str);
                let t = match icon {
                    Some(e) => format!("{e} {}", text()),
                    None => text(),
                };
                let quoted = format!("{indent}> ");
                self.write_in(indent, &quoted, &t, false);
                Children::Render(quoted)
            }
            "code" => {
                let lang = body
                    .get("language")
                    .and_then(Value::as_str)
                    .filter(|l| *l != "plain text")
                    .unwrap_or("");
                let code = text();
                let fence = if code.contains("```") { "````" } else { "```" };
                self.write(indent, &format!("{fence}{lang}\n{code}\n{fence}"), false);
                Children::Skip
            }
            "equation" => {
                if let Some(e) = body.get("expression").and_then(Value::as_str) {
                    self.write(indent, &format!("$$ {e} $$"), false);
                }
                Children::Skip
            }
            "divider" => {
                self.write(indent, "---", false);
                Children::Skip
            }
            "table" => Children::Table(indent.to_owned()),
            "bookmark" | "embed" | "link_preview" => {
                let url = body.get("url").and_then(Value::as_str).unwrap_or("");
                if !url.is_empty() {
                    let caption = rich_text(body.get("caption"));
                    let label = if caption.trim().is_empty() {
                        url.to_owned()
                    } else {
                        one_line(&caption)
                    };
                    self.write(indent, &format!("[{label}]({url})"), false);
                }
                Children::Skip
            }
            "image" | "file" | "pdf" | "video" | "audio" => {
                let caption = rich_text(body.get("caption"));
                let name = body.get("name").and_then(Value::as_str).unwrap_or("");
                let label = if !caption.trim().is_empty() {
                    one_line(&caption)
                } else {
                    name.to_owned()
                };
                if !label.is_empty() {
                    let kind = match block.kind.as_str() {
                        "image" => "Image",
                        "pdf" => "PDF",
                        "video" => "Video",
                        "audio" => "Audio",
                        _ => "File",
                    };
                    self.write(indent, &format!("({kind}: {label})"), false);
                }
                Children::Skip
            }
            "child_page" | "child_database" => {
                let title = block.child_title().unwrap_or("").trim();
                let kind = if block.kind == "child_page" {
                    "Page"
                } else {
                    "Database"
                };
                if !title.is_empty() {
                    self.write(indent, &format!("{kind}: {title}"), false);
                }
                self.out.children.push(ChildRef {
                    kind: if block.kind == "child_page" {
                        ChildKind::Page
                    } else {
                        ChildKind::Database
                    },
                    id: normalize_id(&block.id),
                    title: title.to_owned(),
                });
                Children::Skip
            }
            // Containers without text of their own.
            "column_list" | "column" | "synced_block" => Children::Render(indent.to_owned()),
            _ => Children::Skip,
        }
    }

    /// Appends `text` (each line prefixed with `indent`), separated from the
    /// previous block by a newline (two list items) or a blank line.
    fn write(&mut self, indent: &str, text: &str, tight: bool) {
        self.write_in(indent, indent, text, tight);
    }

    /// Like [`Self::write`], for a block in context `indent` whose lines
    /// carry `prefix` (a quote's `> `). The blank line before it keeps only
    /// what the previous block's prefix shares with `indent`, so a quote's
    /// children stay inside it and two sibling quotes stay apart.
    fn write_in(&mut self, indent: &str, prefix: &str, text: &str, tight: bool) {
        let md = &mut self.out.markdown;
        if !md.is_empty() {
            md.push('\n');
            if !(tight && self.last_tight) {
                md.push_str(common_prefix(&self.last_prefix, indent).trim_end());
                md.push('\n');
            }
        }
        for (i, line) in text.lines().enumerate() {
            if i > 0 {
                md.push('\n');
            }
            md.push_str(prefix);
            md.push_str(line);
        }
        if text.is_empty() {
            md.push_str(prefix.trim_end());
        }
        self.last_tight = tight;
        prefix.clone_into(&mut self.last_prefix);
    }
}

/// Table rows as a Markdown table. Markdown needs a header row, so the
/// first row is used as one even when Notion has no column header.
fn table(rows: &[Block]) -> String {
    let cells: Vec<Vec<String>> = rows
        .iter()
        .filter(|r| r.kind == "table_row")
        .map(|r| {
            r.rest
                .get("table_row")
                .and_then(|t| t.get("cells"))
                .and_then(Value::as_array)
                .map(|cells| {
                    cells
                        .iter()
                        .map(|c| one_line(&rich_text(Some(c))).replace('|', "\\|"))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let width = cells.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let line = |row: &[String]| {
        let mut out = String::from("|");
        for i in 0..width {
            out.push(' ');
            out.push_str(row.get(i).map(String::as_str).unwrap_or(""));
            out.push_str(" |");
        }
        out
    };
    let mut lines = vec![line(&cells[0]), format!("|{}", " --- |".repeat(width))];
    lines.extend(cells[1..].iter().map(|r| line(r)));
    lines.join("\n")
}

/// Rich text as Markdown: plain text, with links kept as `[text](url)`.
fn rich_text(v: Option<&Value>) -> String {
    let Some(v) = v else {
        return String::new();
    };
    let items = Vec::<RichText>::deserialize(v).unwrap_or_default();
    let mut out = String::new();
    for item in &items {
        match &item.href {
            Some(href) if !item.plain_text.trim().is_empty() && item.plain_text != *href => {
                out.push_str(&format!("[{}]({href})", item.plain_text));
            }
            _ => out.push_str(&item.plain_text),
        }
    }
    out
}

fn common_prefix<'s>(a: &'s str, b: &str) -> &'s str {
    let n = a
        .char_indices()
        .zip(b.chars())
        .find(|((_, x), y)| x != y)
        .map(|((i, _), _)| i)
        .unwrap_or_else(|| a.len().min(b.len()));
    &a[..n]
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    /// Blocks by parent id, all invented.
    #[derive(Default)]
    struct Fake {
        children: HashMap<String, Vec<Value>>,
        calls: Mutex<Vec<(String, usize)>>,
    }

    impl Fake {
        fn add(&mut self, parent: &str, blocks: Vec<Value>) -> &mut Self {
            self.children.insert(parent.to_owned(), blocks);
            self
        }
    }

    #[async_trait]
    impl BlockSource for Fake {
        async fn children(&self, id: &str, max: usize) -> Result<Vec<Block>, NotionError> {
            self.calls.lock().unwrap().push((id.to_owned(), max));
            Ok(self
                .children
                .get(id)
                .map(|bs| {
                    bs.iter()
                        .take(max)
                        .map(|b| serde_json::from_value(b.clone()).unwrap())
                        .collect()
                })
                .unwrap_or_default())
        }
    }

    fn rt(text: &str) -> Value {
        json!([{ "type": "text", "plain_text": text, "href": null }])
    }

    fn block(id: &str, kind: &str, body: Value) -> Value {
        json!({ "object": "block", "id": id, "type": kind, "has_children": false, kind: body })
    }

    fn text(id: &str, kind: &str, t: &str) -> Value {
        block(id, kind, json!({ "rich_text": rt(t) }))
    }

    fn parent(mut b: Value) -> Value {
        b["has_children"] = true.into();
        b
    }

    async fn render(fake: &Fake, limits: RenderLimits) -> Rendered {
        render_page(fake, "page", limits).await.unwrap()
    }

    #[tokio::test]
    async fn renders_text_blocks() {
        let mut f = Fake::default();
        f.add(
            "page",
            vec![
                text("b1", "heading_1", "Orbit planner"),
                block(
                    "b2",
                    "paragraph",
                    json!({ "rich_text": [
                        { "type": "text", "plain_text": "See the ", "href": null },
                        { "type": "text", "plain_text": "launch notes", "href": "https://example.com/launch" },
                        { "type": "text", "plain_text": " first.", "href": null }
                    ] }),
                ),
                block("b3", "paragraph", json!({ "rich_text": [] })),
                text("b4", "heading_2", "Milestones"),
                text("b5", "bulleted_list_item", "Pick a rocket"),
                text("b6", "bulleted_list_item", "Fuel it"),
                text("b7", "heading_3", "Order"),
                text("b8", "numbered_list_item", "Count down"),
                text("b9", "numbered_list_item", "Launch"),
                text("b10", "paragraph", "Between lists."),
                text("b11", "numbered_list_item", "Again from one"),
                block("b12", "to_do", json!({ "rich_text": rt("Book the pad"), "checked": true })),
                block("b13", "to_do", json!({ "rich_text": rt("Pack snacks"), "checked": false })),
                text("b14", "quote", "Space is big."),
                block(
                    "b15",
                    "callout",
                    json!({ "rich_text": rt("Mind the weather"), "icon": { "type": "emoji", "emoji": "⚠️" } }),
                ),
                block("b16", "divider", json!({})),
                block(
                    "b17",
                    "code",
                    json!({ "rich_text": rt("fn main() {\n    lift_off();\n}"), "language": "rust" }),
                ),
                block("b18", "code", json!({ "rich_text": rt("plain"), "language": "plain text" })),
            ],
        );
        let r = render(&f, RenderLimits::default()).await;
        let expected = "# Orbit planner

See the [launch notes](https://example.com/launch) first.

## Milestones

- Pick a rocket
- Fuel it

### Order

1. Count down
2. Launch

Between lists.

1. Again from one
- [x] Book the pad
- [ ] Pack snacks

> Space is big.

> ⚠️ Mind the weather

---

```rust
fn main() {
    lift_off();
}
```

```
plain
```
";
        assert_eq!(r.markdown, expected);
        assert_eq!(r.blocks, 18);
        assert!(!r.truncated);
    }

    #[tokio::test]
    async fn nests_children_and_renders_toggles() {
        let mut f = Fake::default();
        f.add(
            "page",
            vec![
                parent(text("li", "bulleted_list_item", "Outer")),
                parent(text("tg", "toggle", "Details")),
                parent(text("q", "quote", "Quoted")),
                parent(block(
                    "h",
                    "heading_2",
                    json!({ "rich_text": rt("Toggle heading"), "is_toggleable": true }),
                )),
            ],
        )
        .add("li", vec![text("li2", "bulleted_list_item", "Inner")])
        .add("tg", vec![text("tg2", "paragraph", "Hidden text")])
        .add("q", vec![text("q2", "paragraph", "Still quoted")])
        .add("h", vec![text("h2", "paragraph", "Under the heading")]);
        let r = render(&f, RenderLimits::default()).await;
        assert_eq!(
            r.markdown,
            "- Outer\n  - Inner\n- Details\n\n  Hidden text\n\n> Quoted\n>\n> Still quoted\n\n\
             ## Toggle heading\n\nUnder the heading\n"
        );
    }

    #[tokio::test]
    async fn renders_tables_links_and_media() {
        let mut f = Fake::default();
        let row = |id: &str, cells: &[&str]| {
            block(
                id,
                "table_row",
                json!({ "cells": cells.iter().map(|c| rt(c)).collect::<Vec<_>>() }),
            )
        };
        f.add(
            "page",
            vec![
                parent(block(
                    "t",
                    "table",
                    json!({ "table_width": 2, "has_column_header": true }),
                )),
                block(
                    "bm",
                    "bookmark",
                    json!({ "url": "https://example.com/specs", "caption": rt("Specs") }),
                ),
                block(
                    "em",
                    "embed",
                    json!({ "url": "https://example.com/board", "caption": [] }),
                ),
                block(
                    "lp",
                    "link_preview",
                    json!({ "url": "https://example.com/pr/1" }),
                ),
                block(
                    "im",
                    "image",
                    json!({ "type": "external", "external": { "url": "https://example.com/a.png" }, "caption": rt("Launch pad sketch") }),
                ),
                block(
                    "fl",
                    "file",
                    json!({ "type": "file", "file": { "url": "https://s3.example.com/x" }, "caption": [], "name": "budget.xlsx" }),
                ),
                block("im2", "image", json!({ "type": "external", "caption": [] })),
            ],
        )
        .add(
            "t",
            vec![
                row("r1", &["Item", "Owner"]),
                row("r2", &["Fuel | oxidiser", "Ada"]),
                row("r3", &["Pad"]),
            ],
        );
        let r = render(&f, RenderLimits::default()).await;
        assert_eq!(
            r.markdown,
            "| Item | Owner |\n| --- | --- |\n| Fuel \\| oxidiser | Ada |\n| Pad |  |\n\n\
             [Specs](https://example.com/specs)\n\n\
             [https://example.com/board](https://example.com/board)\n\n\
             [https://example.com/pr/1](https://example.com/pr/1)\n\n\
             (Image: Launch pad sketch)\n\n\
             (File: budget.xlsx)\n"
        );
        assert!(!r.markdown.contains("s3.example.com"));
        assert_eq!(r.blocks, 10);
    }

    #[tokio::test]
    async fn child_pages_and_databases_are_titles_only() {
        let mut f = Fake::default();
        f.add(
            "page",
            vec![
                parent(block(
                    "cp",
                    "child_page",
                    json!({ "title": "Meeting notes" }),
                )),
                parent(block("cd", "child_database", json!({ "title": "Tasks" }))),
                parent(block(
                    "unk",
                    "some_future_block",
                    json!({ "rich_text": rt("?") }),
                )),
                block("toc", "table_of_contents", json!({})),
                text("end", "paragraph", "The end."),
            ],
        )
        .add("cp", vec![text("x", "paragraph", "secret child page text")])
        .add("cd", vec![text("y", "paragraph", "task row")])
        .add("unk", vec![text("z", "paragraph", "unknown child")]);
        let r = render(&f, RenderLimits::default()).await;
        assert_eq!(
            r.markdown,
            "Page: Meeting notes\n\nDatabase: Tasks\n\nThe end.\n"
        );
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "only the page itself is fetched: {calls:?}");
        let kinds: Vec<(ChildKind, &str)> = r
            .children
            .iter()
            .map(|c| (c.kind, c.title.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                (ChildKind::Page, "Meeting notes"),
                (ChildKind::Database, "Tasks")
            ]
        );
    }

    #[test]
    fn enhanced_markdown_tags_become_links_and_children() {
        let md = "# Wiki\n\nSee <mention-page url=\"https://www.notion.so/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"/> too.\n\n\
                  <page url=\"https://www.notion.so/Infra-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\">Infra</page>\n\
                  <database url=\"https://www.notion.so/cccccccccccccccccccccccccccccccc?v=dddddddddddddddddddddddddddddddd\" inline=\"true\">Decisions</database>\n\n\
                  <unknown url=\"https://www.notion.so/x#y\" alt=\"breadcrumb\"/>\n\n\n\
                  a < b, done.";
        let r = tidy_markdown(md);
        assert_eq!(
            r.markdown,
            "# Wiki\n\nSee <mention-page url=\"https://www.notion.so/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"/> too.\n\n\
             Page: [Infra](https://www.notion.so/Infra-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb)\n\
             Database: [Decisions](https://www.notion.so/cccccccccccccccccccccccccccccccc?v=dddddddddddddddddddddddddddddddd)\n\n\
             a < b, done."
        );
        assert_eq!(
            r.children,
            [
                ChildRef {
                    kind: ChildKind::Page,
                    id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".into(),
                    title: "Infra".into()
                },
                ChildRef {
                    kind: ChildKind::Database,
                    id: "cccccccc-cccc-cccc-cccc-cccccccccccc".into(),
                    title: "Decisions".into()
                },
            ]
        );
    }

    #[tokio::test]
    async fn column_and_synced_containers_are_transparent() {
        let mut f = Fake::default();
        f.add("page", vec![parent(block("cl", "column_list", json!({})))])
            .add(
                "cl",
                vec![
                    parent(block("c1", "column", json!({}))),
                    parent(block("c2", "column", json!({}))),
                ],
            )
            .add("c1", vec![text("p1", "paragraph", "Left")])
            .add(
                "c2",
                vec![parent(block(
                    "s",
                    "synced_block",
                    json!({ "synced_from": null }),
                ))],
            )
            .add("s", vec![text("p2", "paragraph", "Synced")]);
        let r = render(&f, RenderLimits::default()).await;
        assert_eq!(r.markdown, "Left\n\nSynced\n");
    }

    #[tokio::test]
    async fn depth_limit_stops_descending() {
        let mut f = Fake::default();
        f.add("page", vec![parent(text("a", "bulleted_list_item", "one"))])
            .add("a", vec![parent(text("b", "bulleted_list_item", "two"))])
            .add("b", vec![parent(text("c", "bulleted_list_item", "three"))])
            .add("c", vec![text("d", "bulleted_list_item", "four")]);
        let limits = RenderLimits {
            max_depth: 2,
            ..RenderLimits::default()
        };
        let r = render(&f, limits).await;
        assert_eq!(r.markdown, "- one\n  - two\n");
        assert!(r.truncated);
        let fetched: Vec<String> = f
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        assert_eq!(fetched, ["page", "a"]);
    }

    #[tokio::test]
    async fn block_cap_limits_fetching_and_output() {
        let mut f = Fake::default();
        let many: Vec<Value> = (0..50)
            .map(|i| text(&format!("p{i}"), "paragraph", &format!("Line {i}")))
            .collect();
        f.add(
            "page",
            vec![
                parent(text("a", "bulleted_list_item", "first")),
                text("x", "paragraph", "after"),
            ],
        )
        .add("a", many);
        let limits = RenderLimits {
            max_blocks: 5,
            ..RenderLimits::default()
        };
        let r = render(&f, limits).await;
        assert_eq!(r.blocks, 5);
        assert!(r.truncated);
        assert!(r.markdown.contains("Line 2"));
        assert!(!r.markdown.contains("Line 3"));
        // Fetched with the page before the budget ran out.
        assert!(r.markdown.ends_with("after\n"));
        // Never asks for more than the remaining budget plus one.
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls[0], ("page".to_owned(), 6));
        assert_eq!(calls[1], ("a".to_owned(), 4));
    }

    #[tokio::test]
    async fn char_cap_cuts_output() {
        let mut f = Fake::default();
        let many: Vec<Value> = (0..20)
            .map(|i| text(&format!("p{i}"), "paragraph", &"x".repeat(100 + i)))
            .collect();
        f.add("page", many);
        let limits = RenderLimits {
            max_chars: 250,
            ..RenderLimits::default()
        };
        let r = render(&f, limits).await;
        assert!(r.truncated);
        assert!(r.markdown.chars().count() <= 251);
    }

    #[tokio::test]
    async fn empty_page_is_empty() {
        let r = render(&Fake::default(), RenderLimits::default()).await;
        assert_eq!(r, Rendered::default());
    }
}
