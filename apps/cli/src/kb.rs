//! `atrium kb ...`: the knowledge base (ADR 0040). Every subcommand is one
//! `knowledge.*` operation and prints the hub's JSON; lists also print a
//! table (`--format table`) whose `id` column goes straight back into
//! `atrium kb get`.
//!
//! A new subcommand is a variant of [`KbCommand`] and an arm in [`run`].
//! The write subcommands (part 3: `new`, `append`, `edit`, `move`,
//! `delete`) go there too, below the reads.

use atrium_client::HubClient;
use atrium_core::knowledge::{
    KnowledgeDocumentSummary, KnowledgeFilter, KnowledgeKind, KnowledgeListQuery,
    KnowledgeSearchQuery, KnowledgeSource, RefreshKnowledgeRequest,
};
use clap::{Args, Subcommand, ValueEnum};

use super::{Format, Out, cell};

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
    /// path, parent, children, headings (knowledge.get).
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
}
