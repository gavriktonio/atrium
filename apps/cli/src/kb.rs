//! `atrium kb ...`: the knowledge base (ADR 0040). Every subcommand is one
//! `knowledge.*` operation and prints the hub's JSON; lists also print a
//! table (`--format table`) whose `id` column goes straight back into
//! `atrium kb get`.
//!
//! A new subcommand is a variant of [`KbCommand`] and an arm in [`run`].
//! The write subcommands come in three tiers: `new` and `append` are
//! safe, `edit` and `move` need the user's yes first, `delete` is asked
//! every time (`body` reads a body for editing).

use std::path::PathBuf;

use anyhow::Context;
use atrium_client::HubClient;
use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeDocumentSummary,
    KnowledgeFilter, KnowledgeKind, KnowledgeListQuery, KnowledgeSearchQuery, KnowledgeSource,
    MoveKnowledgeRequest, RefreshKnowledgeRequest, UpdateKnowledgeRequest,
};
use clap::{Args, Subcommand, ValueEnum};

use super::{Format, Out, PropArgs, cell, read_file};

#[derive(Subcommand)]
pub(crate) enum KbCommand {
    /// Search the knowledge base, with filters; the best section of each
    /// document, with its id (knowledge.search).
    Search {
        /// What to look for, in words.
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        #[command(flatten)]
        filter: FilterArgs,
        /// How many documents (default 5, at most 20).
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// One document by id, Notion URL or page id: Markdown, properties,
    /// path, parent, children, headings (knowledge.get). For reading; before
    /// editing a body, read it with `atrium kb body`.
    Get {
        document: String,
        /// Only the section under this heading (`Costs`, `Plan > Risks`).
        #[arg(long)]
        section: Option<String>,
        /// Print only the Markdown body.
        #[arg(long)]
        markdown: bool,
    },
    /// Browse documents in path order, paged (knowledge.list).
    List {
        #[command(flatten)]
        filter: FilterArgs,
        /// Start here: the previous answer's `next_offset`.
        #[arg(long)]
        offset: Option<usize>,
        /// Default 50, at most 200.
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// The knowledge sources: purpose, state, documents, last crawl
    /// (knowledge.sources).
    Sources {
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// Read a document, a source, or everything again from Notion now
    /// (knowledge.refresh).
    Refresh {
        /// A source id or name.
        #[arg(long, conflicts_with = "document")]
        source: Option<String>,
        /// A document id, Notion URL or page id.
        #[arg(long)]
        document: Option<String>,
    },
    // ---- Writes: safe (new, append), ask first (edit, move), always ask (delete) ----
    /// A document's body for editing: whether it can be replaced, and the
    /// version `edit --body-version` needs (knowledge.body).
    Body {
        /// The document: its id, Notion URL or page id.
        document: String,
        /// Print only the Markdown, for editing and `--body-file`.
        #[arg(long)]
        markdown: bool,
    },
    /// Safe: a new page under a source or document, or a row of a database
    /// in the knowledge base (knowledge.create).
    New(NewArgs),
    /// Safe: add Markdown at the end of a document's body
    /// (knowledge.append).
    Append {
        /// The document: its id, Notion URL or page id.
        document: String,
        #[command(flatten)]
        text: TextArgs,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Risky, ask the user first: replace the body, change the title or a
    /// row's properties (knowledge.update).
    Edit(Box<EditArgs>),
    /// Risky, ask the user first: move a page under another page of the
    /// knowledge base (knowledge.move).
    Move {
        /// The document: its id, Notion URL or page id.
        document: String,
        /// The new parent: a page source's id or a document.
        #[arg(long)]
        under: String,
        /// Refuse unless the document's title contains this (case-insensitive).
        #[arg(long)]
        expect_title: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Destructive, ask the user every time: move one document to Notion's
    /// trash, where it can be restored (knowledge.delete).
    Delete {
        /// The document: its id, Notion URL or page id.
        document: String,
        /// Refuse unless the document's title contains this (case-insensitive).
        #[arg(long)]
        expect_title: String,
        /// Trash its sub-pages too (refused without this when it has some).
        #[arg(long)]
        with_children: bool,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
}

/// Markdown given inline or from a file.
#[derive(Args)]
pub(crate) struct TextArgs {
    /// Markdown (Notion-flavored, as task bodies).
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// Read the Markdown from a file (`-` for stdin).
    #[arg(long)]
    body_file: Option<PathBuf>,
}

impl TextArgs {
    fn text(&self) -> anyhow::Result<Option<String>> {
        match (&self.body, &self.body_file) {
            (Some(b), _) => Ok(Some(b.clone())),
            (None, Some(f)) => read_file(f).map(Some),
            (None, None) => Ok(None),
        }
    }
}

#[derive(Args)]
pub(crate) struct NewArgs {
    /// Where: a source id (`atrium kb sources`), a document (id, Notion URL
    /// or page id), or a database inside a source.
    #[arg(long)]
    under: String,
    #[arg(long)]
    title: String,
    #[command(flatten)]
    text: TextArgs,
    /// For a row: `Name=value` (JSON when it parses, text otherwise);
    /// repeat for several.
    #[command(flatten)]
    props: PropArgs,
    /// Reuse the same key when retrying, so nothing is created twice.
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Args)]
pub(crate) struct EditArgs {
    /// The document: its id, Notion URL or page id.
    document: String,
    /// Refuse unless the document's title contains this (case-insensitive).
    #[arg(long)]
    expect_title: String,
    #[arg(long)]
    title: Option<String>,
    #[command(flatten)]
    props: PropArgs,
    /// Replace the whole body with this Markdown (needs --body-version).
    #[command(flatten)]
    text: TextArgs,
    /// The version `atrium kb body` gave: refused if the body changed since.
    #[arg(long)]
    body_version: Option<String>,
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum KindArg {
    Page,
    Row,
}

/// Filters of `kb search` and `kb list`.
#[derive(Args)]
pub(crate) struct FilterArgs {
    /// Only this project id.
    #[arg(long)]
    project: Option<String>,
    /// Only this source, by id or name (repeatable; see `kb sources`).
    #[arg(long)]
    source: Vec<String>,
    /// Only documents at or below this: a document (id, URL, page id) or
    /// a path of titles, `Wiki > Infra`.
    #[arg(long)]
    under: Option<String>,
    /// Property equality, `Name=Value` (repeatable; all must hold).
    #[arg(long = "where", value_name = "NAME=VALUE")]
    where_: Vec<String>,
    /// Only the direct children of this document.
    #[arg(long)]
    parent: Option<String>,
    /// Only documents at the top of their source.
    #[arg(long)]
    top_level: bool,
    /// Only pages or only database rows.
    #[arg(long, value_enum)]
    kind: Option<KindArg>,
    /// Only rows of this database (id or URL).
    #[arg(long)]
    database: Option<String>,
    /// Include archived projects (hidden by default).
    #[arg(long)]
    include_archived: bool,
}

impl FilterArgs {
    fn into_filter(self) -> anyhow::Result<KnowledgeFilter> {
        if let Some(w) = self.where_.iter().find(|w| !w.contains('=')) {
            anyhow::bail!("--where {w:?}: give Name=Value");
        }
        Ok(KnowledgeFilter {
            project: self.project,
            source: self.source,
            under: self.under,
            where_: self.where_,
            parent: self.parent,
            top_level: self.top_level,
            kind: self.kind.map(|k| match k {
                KindArg::Page => KnowledgeKind::Page,
                KindArg::Row => KnowledgeKind::Row,
            }),
            database: self.database,
            include_archived: self.include_archived,
        })
    }
}

fn path(p: &[String], title: &str) -> String {
    if p.is_empty() {
        title.to_owned()
    } else {
        p.join(" > ")
    }
}

fn properties(p: &std::collections::BTreeMap<String, Vec<String>>) -> String {
    p.iter()
        .map(|(k, v)| format!("{k}: {}", v.join(", ")))
        .collect::<Vec<_>>()
        .join(" · ")
}

const ID_NOTE: &str = "# id is the document's: pass it to `atrium kb get`; \
                       to the user, name a document by its title, linked to its url";

/// Documents as tab-separated lines under a header.
fn document_table(docs: &[KnowledgeDocumentSummary]) -> Vec<String> {
    let mut lines = vec!["id\tkind\tsource\tpath\tproperties\turl".to_owned()];
    for d in docs {
        lines.push(
            [
                cell(&d.id),
                cell(match d.kind {
                    Some(KnowledgeKind::Row) => "row",
                    Some(KnowledgeKind::Page) => "page",
                    None => "",
                }),
                cell(d.source_name.as_deref().unwrap_or_default()),
                cell(&path(&d.path, &d.title)),
                cell(&properties(&d.properties)),
                cell(d.url.as_deref().unwrap_or_default()),
            ]
            .join("\t"),
        );
    }
    lines
}

fn source_table(sources: &[KnowledgeSource]) -> Vec<String> {
    let mut lines = vec!["id\tstate\tdocuments\tlast_crawl\tname\tpurpose".to_owned()];
    for s in sources {
        lines.push(
            [
                cell(&s.id),
                cell(&s.state),
                s.documents.to_string(),
                cell(
                    &s.last_crawl
                        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default(),
                ),
                cell(&s.name),
                cell(&s.purpose),
            ]
            .join("\t"),
        );
    }
    lines
}

pub(crate) async fn run(hub: &HubClient, out: &Out, c: KbCommand) -> anyhow::Result<()> {
    match c {
        KbCommand::Search {
            query,
            filter,
            limit,
            format,
        } => {
            let q = KnowledgeSearchQuery {
                q: query.join(" "),
                filter: filter.into_filter()?,
                limit,
            };
            let r = hub.search_knowledge(&q).await?;
            if format == Format::Json {
                return out.print(&r);
            }
            let mut lines = vec!["id\tsource\tpath\theading\tsnippet\turl".to_owned()];
            for h in &r.hits {
                lines.push(
                    [
                        cell(h.document_id.as_deref().unwrap_or_default()),
                        cell(h.source_name.as_deref().unwrap_or_default()),
                        cell(&path(&h.path, &h.title)),
                        cell(&h.heading),
                        cell(&h.snippet),
                        cell(h.url.as_deref().unwrap_or_default()),
                    ]
                    .join("\t"),
                );
            }
            if r.hits.is_empty() {
                lines = vec!["# no documents match".into()];
            } else {
                lines.push(ID_NOTE.into());
                lines.push("# a snippet is not the whole document: `atrium kb get <id>`".into());
            }
            println!("{}", lines.join("\n"));
        }
        KbCommand::Get {
            document,
            section,
            markdown,
        } => {
            let d = hub.get_knowledge(&document, section.as_deref()).await?;
            if markdown {
                println!("{}", d.markdown);
            } else {
                out.print(&d)?;
            }
        }
        KbCommand::List {
            filter,
            offset,
            limit,
            format,
        } => {
            let q = KnowledgeListQuery {
                filter: filter.into_filter()?,
                offset,
                limit,
            };
            let l = hub.list_knowledge(&q).await?;
            if format == Format::Json {
                return out.print(&l);
            }
            let mut lines = if l.documents.is_empty() {
                vec!["# no documents match".to_owned()]
            } else {
                document_table(&l.documents)
            };
            let first = q.offset.unwrap_or(0);
            lines.push(format!(
                "# {} to {} of {}{}",
                (first + 1).min(l.total),
                first + l.documents.len(),
                l.total,
                l.next_offset
                    .map(|n| format!("; next page: --offset {n}"))
                    .unwrap_or_default()
            ));
            if !l.documents.is_empty() {
                lines.push(ID_NOTE.into());
            }
            println!("{}", lines.join("\n"));
        }
        KbCommand::Sources { format } => {
            let s = hub.knowledge_sources().await?;
            if format == Format::Json {
                return out.print(&s);
            }
            let mut lines = source_table(&s.sources);
            lines.push(
                "# id goes to --source; read each purpose before relying on or adding to a source"
                    .into(),
            );
            println!("{}", lines.join("\n"));
        }
        KbCommand::Refresh { source, document } => {
            let r = RefreshKnowledgeRequest { source, document };
            out.print(&hub.refresh_knowledge(&r).await?)?;
        }
        KbCommand::Body { document, markdown } => {
            let b = hub.knowledge_body(&document).await?;
            if markdown {
                print!("{}", b.markdown);
            } else {
                out.print(&b)?;
            }
        }
        KbCommand::New(a) => {
            let req = CreateKnowledgeRequest {
                under: a.under,
                title: a.title,
                body: a.text.text()?,
                properties: a.props.properties()?,
                idempotency_key: a.idempotency_key,
            };
            out.print(&hub.create_knowledge(&req).await?)?;
        }
        KbCommand::Append {
            document,
            text,
            idempotency_key,
        } => {
            let markdown = text
                .text()?
                .context("give the Markdown to add: --body or --body-file")?;
            let req = AppendKnowledgeRequest {
                markdown,
                idempotency_key,
            };
            out.print(&hub.append_knowledge(&document, &req).await?)?;
        }
        KbCommand::Edit(a) => {
            let a = *a;
            let req = UpdateKnowledgeRequest {
                expect_title: a.expect_title,
                title: a.title,
                properties: a.props.properties()?,
                body: a.text.text()?,
                body_version: a.body_version,
                idempotency_key: a.idempotency_key,
            };
            out.print(&hub.update_knowledge(&a.document, &req).await?)?;
        }
        KbCommand::Move {
            document,
            under,
            expect_title,
            idempotency_key,
        } => {
            let req = MoveKnowledgeRequest {
                under,
                expect_title,
                idempotency_key,
            };
            out.print(&hub.move_knowledge(&document, &req).await?)?;
        }
        KbCommand::Delete {
            document,
            expect_title,
            with_children,
            idempotency_key,
        } => {
            let q = DeleteKnowledgeQuery {
                expect_title,
                with_children,
                idempotency_key,
            };
            out.print(&hub.delete_knowledge(&document, &q).await?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_repeat_and_check_name_value() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "atrium",
            "kb",
            "list",
            "--source",
            "Wiki",
            "--source",
            "Decisions",
            "--where",
            "Status=Accepted",
            "--where",
            "Tags=hosting",
            "--kind",
            "row",
            "--under",
            "Wiki > Infra",
        ])
        .unwrap();
        let crate::Command::Kb(KbCommand::List { filter, .. }) = cli.command else {
            panic!("not kb list");
        };
        let f = filter.into_filter().unwrap();
        assert_eq!(f.source, ["Wiki", "Decisions"]);
        assert_eq!(f.where_, ["Status=Accepted", "Tags=hosting"]);
        assert_eq!(f.kind, Some(KnowledgeKind::Row));
        assert_eq!(f.under.as_deref(), Some("Wiki > Infra"));

        let cli = crate::Cli::try_parse_from(["atrium", "kb", "search", "x", "--where", "Status"])
            .unwrap();
        let crate::Command::Kb(KbCommand::Search { filter, .. }) = cli.command else {
            panic!("not kb search");
        };
        assert!(filter.into_filter().is_err());
    }

    #[test]
    fn document_tables_lead_with_the_id() {
        let d: KnowledgeDocumentSummary = serde_json::from_value(json!({
            "id": "notion:personal:a1", "title": "Rent a VPS", "url": "https://notion.so/a1",
            "project": null, "account": "personal", "page_id": "a1",
            "source_id": "config:wiki", "source_name": "Wiki", "kind": "row",
            "path": ["Wiki", "Decisions", "Rent a VPS"], "parent_id": null, "database": null,
            "properties": { "Status": ["Accepted"], "Tags": ["hosting", "cost"] },
            "updated_at": null
        }))
        .unwrap();
        let t = document_table(&[d]);
        assert_eq!(t[0], "id\tkind\tsource\tpath\tproperties\turl");
        assert_eq!(
            t[1],
            "notion:personal:a1\trow\tWiki\tWiki > Decisions > Rent a VPS\t\
             Status: Accepted · Tags: hosting, cost\thttps://notion.so/a1"
        );
    }

    fn parse(args: &[&str]) -> Result<KbCommand, clap::Error> {
        use clap::Parser;
        let mut all = vec!["atrium", "kb"];
        all.extend(args);
        match crate::Cli::try_parse_from(all)?.command {
            crate::Command::Kb(c) => Ok(c),
            _ => unreachable!(),
        }
    }

    #[test]
    fn risky_and_destructive_commands_need_expect_title() {
        assert!(parse(&["edit", "doc", "--title", "New"]).is_err());
        assert!(parse(&["move", "doc", "--under", "wiki"]).is_err());
        assert!(parse(&["delete", "doc"]).is_err());
        assert!(parse(&["delete", "doc", "--expect-title", "plan", "--with-children"]).is_ok());
        let Ok(KbCommand::New(a)) = parse(&[
            "new",
            "--under",
            "config:personal:x",
            "--title",
            "Plan",
            "--set",
            "Status=Accepted",
            "--set",
            "Tags=[\"a\",\"b\"]",
            "--body",
            "Hello",
        ]) else {
            panic!("new parses");
        };
        let props = a.props.properties().unwrap();
        assert_eq!(props["Status"], "Accepted");
        assert_eq!(props["Tags"], serde_json::json!(["a", "b"]));
        assert_eq!(a.text.text().unwrap().as_deref(), Some("Hello"));
        assert!(parse(&["append", "doc", "--body", "x", "--body-file", "f"]).is_err());
    }
}
