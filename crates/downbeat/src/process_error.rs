//! Why a downbeat process (a role, a command such as `run-once`, or a child) stopped. Only printed
//! before the process exits, so it stays inside the crate; library calls return [`crate::Error`].

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProcessError {
    #[error(transparent)]
    Engine(#[from] crate::Error),
    #[error("{what}: {source}")]
    Io {
        what: String,
        #[source]
        source: std::io::Error,
    },
    /// A command-line option or an environment variable is refused.
    #[error("{0}")]
    Refused(String),
    /// The console could not start.
    #[cfg(feature = "console")]
    #[error(transparent)]
    Console(#[from] crate::console::Error),
    /// A command-line option that should hold JSON does not.
    #[error("{what} is not JSON: {source}")]
    NotJson {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// A call to a server's RPC did not answer a result: the server's refusal, or why it was not
    /// reached, with every cause.
    #[cfg(feature = "client")]
    #[error("{}", with_causes(.0))]
    Rpc(#[from] crate::rpc::Error),
    #[error("the worker's socket descriptor {0:?} is not a number")]
    Descriptor(String),
    #[error("the connection to the worker closed")]
    WorkerGone,
    /// A role's tokio task panicked.
    #[error(transparent)]
    Role(#[from] tokio::task::JoinError),
}

impl ProcessError {
    pub(crate) fn io(what: impl Into<String>, source: std::io::Error) -> ProcessError {
        ProcessError::Io { what: what.into(), source }
    }
}

/// An error's sentence followed by each of its causes', since a process prints only its last error.
#[cfg(feature = "client")]
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        text.push_str(": ");
        text.push_str(&next.to_string());
        cause = next.source();
    }
    text
}

impl From<sqlx::Error> for ProcessError {
    fn from(error: sqlx::Error) -> ProcessError {
        ProcessError::Engine(crate::Error::database(error))
    }
}
