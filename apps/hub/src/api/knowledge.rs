//! Handlers of the knowledge operations (ADR 0040), thin wrappers over
//! [`crate::service::knowledge`]. Searches and listings parse their own
//! query strings, because `source` and `where` repeat.
//!
//! Part 3's write handlers (`knowledge.create`, `.update`, `.delete`) go
//! in this module too.

use std::sync::Arc;

use atrium_core::api::SearchResponse;
use atrium_core::knowledge::{
    KnowledgeDocument, KnowledgeDocumentList, KnowledgeGetQuery, KnowledgeRefreshReport,
    KnowledgeSourceList, RefreshKnowledgeRequest,
};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, RawQuery, State};

use super::{Api, ApiResult};
use crate::service::knowledge as service;
use crate::tokens::Principal;

pub(super) async fn search(
    State(api): State<Arc<Api>>,
    caller: Principal,
    RawQuery(raw): RawQuery,
) -> ApiResult<SearchResponse> {
    let q = service::parse_search_query(raw.as_deref())?;
    Ok(Json(service::search(&api, &caller, q).await?))
}

pub(super) async fn list(
    State(api): State<Arc<Api>>,
    caller: Principal,
    RawQuery(raw): RawQuery,
) -> ApiResult<KnowledgeDocumentList> {
    let q = service::parse_list_query(raw.as_deref())?;
    Ok(Json(service::list(&api, &caller, q).await?))
}

pub(super) async fn get(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
    q: Result<Query<KnowledgeGetQuery>, QueryRejection>,
) -> ApiResult<KnowledgeDocument> {
    let Query(q) = q?;
    Ok(Json(service::get(&api, &caller, &document, q).await?))
}

pub(super) async fn sources(
    State(api): State<Arc<Api>>,
    caller: Principal,
) -> ApiResult<KnowledgeSourceList> {
    Ok(Json(service::sources(&api, &caller).await?))
}

pub(super) async fn refresh(
    State(api): State<Arc<Api>>,
    caller: Principal,
    body: Result<Json<RefreshKnowledgeRequest>, JsonRejection>,
) -> ApiResult<KnowledgeRefreshReport> {
    let Json(r) = body?;
    Ok(Json(service::refresh(&api, &caller, r).await?))
}
