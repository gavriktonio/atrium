//! Email the hub read (M8): `messages.list` and `messages.get`. Each needs
//! `messages:read` for the message's account.

use atrium_core::api::{MessageItem, MessageList, MessageListQuery};

use super::{Error, Result};
use crate::api::Api;
use crate::messages::parse_message_ref;
use crate::tokens::{Forbidden, Principal, Scope};

/// The accounts whose messages the caller may read; 403 without any
/// `messages:read` scope.
fn readable(api: &Api, p: &Principal) -> Result<Vec<String>> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::MessagesRead(_)));
    if !any {
        return Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::MessagesRead(None),
        }
        .into());
    }
    Ok(api
        .messages
        .accounts()?
        .into_iter()
        .filter(|a| p.allows(&Scope::MessagesRead(Some(a.clone()))))
        .collect())
}

pub fn list_messages(api: &Api, p: &Principal, q: MessageListQuery) -> Result<MessageList> {
    let accounts = readable(api, p)?;
    if let Some(a) = &q.account {
        p.require(&Scope::MessagesRead(Some(a.clone())))?;
    }
    Ok(api.messages.list(&q, &accounts)?)
}

pub fn get_message(api: &Api, p: &Principal, r: &str) -> Result<MessageItem> {
    let (account, id) =
        parse_message_ref(r).ok_or_else(|| Error::BadInput(format!("bad message ref {r:?}")))?;
    p.require(&Scope::MessagesRead(Some(account.to_owned())))?;
    api.messages
        .get(account, id)?
        .map(|s| s.item)
        .ok_or_else(|| Error::NotFound(format!("no message {r}")))
}
