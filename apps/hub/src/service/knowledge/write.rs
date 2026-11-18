//! Writing to the knowledge base (ADR 0040, part 3): the `knowledge.*`
//! write operations in three tiers, plus the body read they need. The
//! request and answer types are in [`atrium_core::knowledge`].
//!
//! - **Safe** (agents may do these when the work calls for it):
//!   [`create`] a page under a source or a document, or a row of a
//!   database in the knowledge base; [`append`] Markdown to a body.
//! - **Risky** (only after the user said yes in the conversation):
//!   [`update`] (replace the body, change the title or properties) and
//!   [`move_document`]. Both need `expect_title`; a body replacement also
//!   needs the version [`body`] gave.
//! - **Destructive** (ask every time, one document at a time):
//!   [`delete`] to Notion's trash; never a source's root, never a
//!   document with sub-pages unless `with_children`.
//!
//! The hub cannot know whether the user agreed, so the asking is a rule
//! for agents (the skill and tool descriptions); these guards limit the
//! damage of a mistake. Nothing here changes a database's schema, adds or
//! removes sources, or deletes in bulk.
//!
//! Every write needs `knowledge:write:<account>` (no older scope covers
//! it), a writable account, and a target inside the knowledge base. It
//! goes through the outbox and the audit log as the token's name, and the
//! page is re-indexed as soon as it is written.

use std::sync::Arc;

use atrium_core::api::WriteStatus;
use atrium_core::connector::BodyEdit;
pub use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeBody,
    KnowledgeWriteResult, MoveKnowledgeRequest, UpdateKnowledgeRequest, WrittenDocument,
};
use atrium_kb::StoredDocument;
use serde_json::Map;

use super::knowledge;
use crate::api::Api;
use crate::knowledge::Knowledge;
use crate::knowledge::write::{self as kw, KbWrite, NewParent, collapse};
use crate::service::{Error, MAX_TITLE, Result, bad, write_key};
use crate::tokens::{Forbidden, Principal, Scope};

/// Longest Markdown a write takes (as for task bodies).
pub const MAX_BODY: usize = 50_000;

/// 403 without any `knowledge:write` scope, before anything is resolved.
fn may_write_somewhere(p: &Principal) -> Result<()> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::KnowledgeWrite(_)));
    if any {
        Ok(())
    } else {
        Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::KnowledgeWrite(None),
        }
        .into())
    }
}

/// The accounts a caller may name documents in: those it may read or
/// write knowledge in.
fn reachable(api: &Api, p: &Principal) -> Vec<String> {
    api.hub
        .accounts()
        .iter()
        .map(|a| a.id.clone())
        .filter(|a| {
            p.allows(&Scope::TasksRead(Some(a.clone())))
                || p.allows(&Scope::KnowledgeWrite(Some(a.clone())))
        })
        .collect()
}

/// The token may write knowledge in `account`, and the hub may.
fn check_account(api: &Api, p: &Principal, account: &str) -> Result<()> {
    p.require(&Scope::KnowledgeWrite(Some(account.to_owned())))?;
    if !api.hub.is_writable(account) {
        return Err(Error::Conflict(format!(
            "account {account:?} is read-only: the hub never writes to it"
        )));
    }
    Ok(())
}

fn check_title(t: &str) -> Result<String> {
    let t = t.trim();
    if t.is_empty() {
        return bad("the title is empty");
    }
    if t.chars().count() > MAX_TITLE {
        return bad(format!("the title is over {MAX_TITLE} characters"));
    }
    Ok(t.to_owned())
}

fn check_markdown(what: &str, md: &str) -> Result<()> {
    if md.chars().count() > MAX_BODY {
        return bad(format!("the {what} is over {MAX_BODY} characters"));
    }
    Ok(())
}

fn expected(e: &str) -> Result<String> {
    let e = collapse(e);
    if e.is_empty() {
        return bad("expect_title is empty: give part of the document's current title");
    }
    Ok(e)
}

fn ids(d: &StoredDocument) -> Result<(String, String)> {
    match (&d.meta.account, &d.meta.page_id) {
        (Some(a), Some(p)) => Ok((a.clone(), atrium_notion::schema::normalize_id(p))),
        _ => Err(Error::NotFound(format!("{} is not a Notion page", d.id))),
    }
}

/// The current title (from Notion now, else the index) must contain
/// `expect`.
async fn check_expected(
    kb: &Knowledge,
    d: &StoredDocument,
    expect: &str,
    what: &str,
) -> Result<String> {
    let (account, page) = ids(d)?;
    let title = match kb.live_page(&account, &page).await {
        Ok(p) if p.trashed => {
            return Err(Error::NotFound(format!(
                "{:?} is in Notion's trash",
                d.title
            )));
        }
        Ok(p) => p.title,
        Err(Error::NotFound(m)) => return Err(Error::NotFound(m)),
        Err(_) => d.title.clone(),
    };
    if !collapse(&title).contains(expect) {
        return Err(Error::Conflict(format!(
            "{} is {title:?}, which does not contain {expect:?}: nothing was {what}",
            d.id
        )));
    }
    Ok(title)
}

/// Sends the write now and waits up to the hub's send timeout, as task
/// writes do; then reports where it stands and the document written.
async fn send(
    api: &Api,
    kb: &Arc<Knowledge>,
    account: &str,
    outbox_id: i64,
    title: &str,
) -> Result<KnowledgeWriteResult> {
    let (k, a) = (kb.clone(), account.to_owned());
    let flush = tokio::spawn(async move { k.send_writes(&a).await });
    let report = match tokio::time::timeout(api.send_timeout, flush).await {
        Ok(Ok(reports)) => reports.into_iter().find(|r| r.outbox_id == outbox_id),
        _ => None,
    };
    let (status, error, page, doc) = match report {
        Some(r) => (r.status, r.error, r.page_id, r.document),
        None => {
            let (s, e, p) = kb.write_outcome(outbox_id).await?;
            (s, e, p, None)
        }
    };
    let document = match page {
        Some(page) => {
            let id = doc.unwrap_or_else(|| crate::knowledge::document_id(account, &page));
            let stored = kb.find_document(&id, &[account.to_owned()]).await.ok();
            Some(match stored {
                Some(d) if status != WriteStatus::Failed => WrittenDocument {
                    id: d.id,
                    title: d.title,
                    url: d.url,
                    path: d.meta.path,
                    indexed: true,
                },
                _ => WrittenDocument {
                    id,
                    title: title.to_owned(),
                    url: Some(kw::page_url(&page)),
                    path: Vec::new(),
                    indexed: false,
                },
            })
        }
        None => None,
    };
    Ok(KnowledgeWriteResult {
        status,
        outbox_id,
        document,
        error,
    })
}

/// Safe: a new page under a source or a document, or a new row.
pub async fn create(
    api: &Api,
    p: &Principal,
    req: CreateKnowledgeRequest,
) -> Result<KnowledgeWriteResult> {
    may_write_somewhere(p)?;
    let kb = knowledge(api)?;
    let title = check_title(&req.title)?;
    let markdown = req.body.filter(|b| !b.trim().is_empty());
    if let Some(b) = &markdown {
        check_markdown("body", b)?;
    }
    let target = kb
        .resolve_target(&req.under, &reachable(api, p), &api.registry())
        .await?;
    check_account(api, p, &target.account)?;
    let properties = match &target.parent {
        NewParent::Page { .. } if !req.properties.is_empty() => {
            return bad(format!(
                "properties are for rows of a database; {:?} is a page, so the new document is a page",
                target.name
            ));
        }
        NewParent::Page { .. } => Map::new(),
        NewParent::DataSource { data_source_id, .. } => {
            let dir = api.hub.connector().directory();
            kb.encode_properties(&target.account, data_source_id, &req.properties, &dir)
                .await?
        }
    };
    let key = write_key(p, req.idempotency_key.as_deref())?;
    let write = KbWrite::Create {
        parent: target.parent.clone(),
        title: title.clone(),
        properties,
        markdown,
    };
    let id = kb
        .queue_write(
            &target.account,
            kw::CREATE,
            &write,
            &key,
            &p.name,
            target.document.as_deref(),
        )
        .await?;
    send(api, kb, &target.account, id, &title).await
}

/// Safe: Markdown added at the end of a document's body; nothing is lost.
pub async fn append(
    api: &Api,
    p: &Principal,
    r: &str,
    req: AppendKnowledgeRequest,
) -> Result<KnowledgeWriteResult> {
    may_write_somewhere(p)?;
    let kb = knowledge(api)?;
    if req.markdown.trim().is_empty() {
        return bad("the Markdown to append is empty");
    }
    check_markdown("Markdown", &req.markdown)?;
    let d = kb.find_document(r, &reachable(api, p)).await?;
    let (account, page) = ids(&d)?;
    check_account(api, p, &account)?;
    let key = write_key(p, req.idempotency_key.as_deref())?;
    let write = KbWrite::Append {
        page_id: page,
        markdown: req.markdown,
    };
    let id = kb
        .queue_write(&account, kw::APPEND, &write, &key, &p.name, Some(&d.id))
        .await?;
    send(api, kb, &account, id, &d.title).await
}

/// Risky: replace the body, change the title or properties.
pub async fn update(
    api: &Api,
    p: &Principal,
    r: &str,
    req: UpdateKnowledgeRequest,
) -> Result<KnowledgeWriteResult> {
    may_write_somewhere(p)?;
    let kb = knowledge(api)?;
    let expect = expected(&req.expect_title)?;
    let title = req.title.as_deref().map(check_title).transpose()?;
    let body = match (req.body, req.body_version) {
        (Some(md), Some(v)) if !v.trim().is_empty() => {
            check_markdown("body", &md)?;
            Some((md, v.trim().to_owned()))
        }
        (Some(_), _) => {
            return bad(
                "replacing a body needs body_version: read it with knowledge.body first, and pass its version",
            );
        }
        (None, Some(_)) => return bad("body_version goes with body"),
        (None, None) => None,
    };
    if title.is_none() && req.properties.is_empty() && body.is_none() {
        return bad("nothing to change: give title, properties or body (with body_version)");
    }
    let d = kb.find_document(r, &reachable(api, p)).await?;
    let (account, page) = ids(&d)?;
    check_account(api, p, &account)?;
    check_expected(kb, &d, &expect, "changed").await?;
    let properties = if req.properties.is_empty() {
        Map::new()
    } else {
        let ds = kb.row_data_source(&account, &page).await?;
        let dir = api.hub.connector().directory();
        kb.encode_properties(&account, &ds, &req.properties, &dir)
            .await?
    };
    let body = match body {
        Some((markdown, base)) => {
            let now = kb.page_body(&account, &page).await?;
            if !now.editable {
                return Err(Error::Conflict(format!(
                    "the body of {:?} cannot be replaced, since {}: append to it, or edit it in Notion",
                    d.title,
                    now.reason.as_deref().unwrap_or("it is not editable")
                )));
            }
            if now.version != base && now.markdown != markdown {
                return Err(Error::Conflict(format!(
                    "the body of {:?} changed since it was read (version {base}, now {}): read it again with knowledge.body; nothing was changed",
                    d.title, now.version
                )));
            }
            Some(BodyEdit::Replace {
                markdown,
                base: Some(base),
            })
        }
        None => None,
    };
    let key = write_key(p, req.idempotency_key.as_deref())?;
    let shown = title.clone().unwrap_or_else(|| d.title.clone());
    let write = KbWrite::Update {
        page_id: page,
        title,
        properties,
        body,
    };
    let id = kb
        .queue_write(&account, kw::UPDATE, &write, &key, &p.name, Some(&d.id))
        .await?;
    send(api, kb, &account, id, &shown).await
}

/// Risky: under another page of the knowledge base, in the same account.
pub async fn move_document(
    api: &Api,
    p: &Principal,
    r: &str,
    req: MoveKnowledgeRequest,
) -> Result<KnowledgeWriteResult> {
    may_write_somewhere(p)?;
    let kb = knowledge(api)?;
    let expect = expected(&req.expect_title)?;
    let accounts = reachable(api, p);
    let d = kb.find_document(r, &accounts).await?;
    let (account, page) = ids(&d)?;
    check_account(api, p, &account)?;
    if d.meta.kind.as_deref() == Some("row") {
        return bad(format!(
            "{:?} is a row of a database: rows stay in their database",
            d.title
        ));
    }
    if let Some(s) = kb.source_rooted_at(&account, &page).await? {
        return Err(Error::Conflict(format!(
            "{:?} is the root of source {s}: change the source instead",
            d.title
        )));
    }
    let target = kb
        .resolve_target(&req.under, &accounts, &api.registry())
        .await?;
    let NewParent::Page { page_id: parent } = &target.parent else {
        return bad(format!(
            "{:?} is a database: documents move under pages only",
            target.name
        ));
    };
    if target.account != account {
        return bad("documents move within their Notion account only");
    }
    if let Some(t) = &target.document {
        if kb.is_within(t, &d.id).await? {
            return bad(format!(
                "{:?} is {:?} or below it: a page cannot go under itself",
                target.name, d.title
            ));
        }
        if d.meta.parent_id.as_deref() == Some(t.as_str()) {
            return bad(format!("{:?} is already under {:?}", d.title, target.name));
        }
    }
    let title = check_expected(kb, &d, &expect, "moved").await?;
    let key = write_key(p, req.idempotency_key.as_deref())?;
    let write = KbWrite::Move {
        page_id: page,
        parent_page: parent.clone(),
    };
    let id = kb
        .queue_write(&account, kw::MOVE, &write, &key, &p.name, Some(&d.id))
        .await?;
    send(api, kb, &account, id, &title).await
}

/// Destructive: one document to Notion's trash (it can be restored there).
pub async fn delete(
    api: &Api,
    p: &Principal,
    r: &str,
    q: DeleteKnowledgeQuery,
) -> Result<KnowledgeWriteResult> {
    may_write_somewhere(p)?;
    let kb = knowledge(api)?;
    let expect = expected(&q.expect_title)?;
    let d = kb.find_document(r, &reachable(api, p)).await?;
    let (account, page) = ids(&d)?;
    check_account(api, p, &account)?;
    if let Some(s) = kb.source_rooted_at(&account, &page).await? {
        return Err(Error::Conflict(format!(
            "{:?} is the root of source {s}: it is never deleted here (turn the source off instead)",
            d.title
        )));
    }
    let children = kb.children_of(&d.id).await?;
    if !children.is_empty() && !q.with_children {
        let names: Vec<String> = children
            .iter()
            .take(5)
            .map(|c| format!("{:?}", c.title))
            .collect();
        return Err(Error::Conflict(format!(
            "{:?} has {} sub-page(s) or row(s) ({}{}): nothing was deleted. Ask the user; pass with_children to trash them with it",
            d.title,
            children.len(),
            names.join(", "),
            if children.len() > names.len() {
                ", ..."
            } else {
                ""
            }
        )));
    }
    let title = check_expected(kb, &d, &expect, "deleted").await?;
    let key = write_key(p, q.idempotency_key.as_deref())?;
    let write = KbWrite::Trash {
        page_id: page,
        with_children: q.with_children,
    };
    let id = kb
        .queue_write(&account, kw::DELETE, &write, &key, &p.name, Some(&d.id))
        .await?;
    send(api, kb, &account, id, &title).await
}

/// A document's body for editing: editable or not, with its version.
pub async fn body(api: &Api, p: &Principal, r: &str) -> Result<KnowledgeBody> {
    let kb = knowledge(api)?;
    let scope = crate::service::knowledge_scope(api, p, true).await?;
    let accounts = scope.accounts.unwrap_or_default();
    let d = kb.find_document(r, &accounts).await?;
    let (account, page) = ids(&d)?;
    let b = kb.page_body(&account, &page).await?;
    let writable = api.hub.is_writable(&account);
    Ok(KnowledgeBody {
        document_id: d.id,
        title: d.title,
        url: d.url,
        markdown: b.markdown,
        editable: b.editable && writable,
        reason: match b.reason {
            None if b.editable && !writable => Some("the account is read-only".into()),
            reason => reason,
        },
        version: b.version,
        truncated: b.truncated,
    })
}
