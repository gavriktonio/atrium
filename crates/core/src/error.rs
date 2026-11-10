use thiserror::Error;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("config: {0}")]
    Config(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("mapping: {0}")]
    Mapping(String),
    /// The remote system rejected or failed the request.
    #[error("{connector}: {message}")]
    Connector { connector: String, message: String },
    /// Rate limited; retry after the given number of seconds.
    #[error("rate limited, retry after {0}s")]
    RateLimited(u64),
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// A write may or may not have been applied (timeout or server error
    /// after it was sent). Retry later with the same idempotency key; the
    /// connector checks the target before writing again.
    #[error("needs reconciliation: {0}")]
    NeedsReconciliation(String),
    /// The target changed since the caller read it; nothing was written.
    #[error("conflict: {0}")]
    Conflict(String),
    #[error(transparent)]
    Other(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
    pub fn connector(connector: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Connector {
            connector: connector.into(),
            message: message.into(),
        }
    }
}
