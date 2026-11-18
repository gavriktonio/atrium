//! Handlers of the knowledge operations (ADR 0040), thin wrappers over
//! [`crate::service::knowledge`]. Searches and listings parse their own
//! query strings, because `source` and `where` repeat.
//!
//! The write handlers (`knowledge.body`, `.create`, `.append`,
//! `.update`, `.move`, `.delete`) wrap [`crate::service::knowledge::write`].

use std::sync::Arc;

use atrium_core::api::SearchResponse;
use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeBody,
    KnowledgeDocument, KnowledgeDocumentList, KnowledgeGetQuery, KnowledgeRefreshReport,
    KnowledgeSourceList, KnowledgeWriteResult, MoveKnowledgeRequest, RefreshKnowledgeRequest,
    UpdateKnowledgeRequest,
};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, RawQuery, State};

use super::{Api, ApiResult};
use crate::service::knowledge::{self as service, write};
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

// ---- Writes ----

pub(super) async fn body(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
) -> ApiResult<KnowledgeBody> {
    Ok(Json(write::body(&api, &caller, &document).await?))
}

pub(super) async fn create(
    State(api): State<Arc<Api>>,
    caller: Principal,
    req: Result<Json<CreateKnowledgeRequest>, JsonRejection>,
) -> ApiResult<KnowledgeWriteResult> {
    Ok(Json(write::create(&api, &caller, req?.0).await?))
}

pub(super) async fn append(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
    req: Result<Json<AppendKnowledgeRequest>, JsonRejection>,
) -> ApiResult<KnowledgeWriteResult> {
    Ok(Json(write::append(&api, &caller, &document, req?.0).await?))
}

pub(super) async fn update(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
    req: Result<Json<UpdateKnowledgeRequest>, JsonRejection>,
) -> ApiResult<KnowledgeWriteResult> {
    Ok(Json(write::update(&api, &caller, &document, req?.0).await?))
}

pub(super) async fn move_document(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
    req: Result<Json<MoveKnowledgeRequest>, JsonRejection>,
) -> ApiResult<KnowledgeWriteResult> {
    Ok(Json(
        write::move_document(&api, &caller, &document, req?.0).await?,
    ))
}

pub(super) async fn delete(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(document): Path<String>,
    q: Result<Query<DeleteKnowledgeQuery>, QueryRejection>,
) -> ApiResult<KnowledgeWriteResult> {
    let Query(q) = q?;
    Ok(Json(write::delete(&api, &caller, &document, q).await?))
}
