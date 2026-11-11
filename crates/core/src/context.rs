//! Knowledge-base contracts: any source can push documents in, and AI jobs
//! search them for context.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Result;
use crate::model::ProjectId;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    /// Stable id within the source, e.g. `notion:personal/<page_id>`.
    pub id: String,
    /// Source kind, e.g. `notion`, `openwhispr`, `email`, `repo`.
    pub source: String,
    pub title: String,
    /// Plain text or Markdown.
    pub body: String,
    pub url: Option<String>,
    pub project: Option<ProjectId>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub text: String,
    pub limit: usize,
    pub project: Option<ProjectId>,
    pub sources: Vec<String>,
    /// Leave out documents of these projects (archived ones).
    pub exclude_projects: Vec<ProjectId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub document_id: String,
    pub title: String,
    pub snippet: String,
    pub url: Option<String>,
    pub project: Option<ProjectId>,
    pub score: f32,
}

#[async_trait]
pub trait KnowledgeBase: Send + Sync {
    async fn upsert(&self, doc: Document) -> Result<()>;
    async fn delete(&self, document_id: &str) -> Result<()>;
    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>>;
}
