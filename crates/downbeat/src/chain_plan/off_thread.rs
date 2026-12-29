//! Asking the product's rules many times, on a thread that may block.

/// Why a question has no answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum NotAnswered {
    /// A rule of the product failed, or the task is not in this build.
    #[error("{0}")]
    Rule(String),
    #[error("the database failed")]
    Database(#[from] sqlx::Error),
    #[error("the server is stopping")]
    Stopping,
}

/// The answer to `question`, asked where it holds up nothing else.
pub(crate) async fn off_thread<T: Send + 'static>(
    question: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, NotAnswered> {
    match tokio::task::spawn_blocking(question).await {
        Ok(answer) => answer.map_err(NotAnswered::Rule),
        Err(join) if join.is_cancelled() => Err(NotAnswered::Stopping),
        Err(join) => Err(NotAnswered::Rule(join.to_string())),
    }
}
