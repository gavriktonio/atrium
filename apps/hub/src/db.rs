//! Keeping SQLite off the async runtime. The hub shares one SQLite
//! connection behind a mutex ([`lifehub_store::Db`]). A long knowledge-base
//! transaction, or a busy wait on the file, holds it for a while, and a
//! runtime worker blocked on that lock stalls every task scheduled on it:
//! other requests, SSE keep-alives, the background jobs.
//!
//! So async code never locks it directly. It moves the work to tokio's
//! blocking pool with [`blocking`] (as `notion::SqliteIdempotencyStore` and
//! `lifehub_kb` do), or, in a synchronous callback that cannot await (a
//! sync batch handed over by the connector), runs it with [`in_place`].

use tokio::runtime::{Handle, RuntimeFlavor};

/// Runs `f` (database work) on the blocking pool and waits for it. A panic
/// in `f` is resumed here, as if `f` had run inline.
pub async fn blocking<T, F>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) => match e.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Only when the runtime shuts down before the task ran.
            Err(e) => panic!("database task did not run: {e}"),
        },
    }
}

/// Runs `f` (database work) on this thread, first telling a multi-threaded
/// runtime that the worker is about to block, so its other tasks move to
/// another worker. On a current-thread runtime (tests, the CLI) it simply
/// runs `f`.
pub fn in_place<T>(f: impl FnOnce() -> T) -> T {
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn blocking_returns_the_value_and_resumes_panics() {
        assert_eq!(blocking(|| 7).await, 7);
        let panicked = tokio::spawn(blocking(|| -> () { panic!("boom") })).await;
        assert!(panicked.unwrap_err().is_panic());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn in_place_runs_on_both_runtime_flavors() {
        assert_eq!(in_place(|| 1), 1);
        assert_eq!(
            tokio::task::spawn_blocking(|| in_place(|| 2))
                .await
                .unwrap(),
            2
        );
    }
}
