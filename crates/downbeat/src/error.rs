//! What the library's entry points (`migrate`, `InAppClient`) can fail with.

/// Why connecting, migrating or starting a task through [`crate::InAppClient`] failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The definition did not build; `check` lists the same problems.
    #[error("the definition has problems; `check` lists them:\n  {}", problems.join("\n  "))]
    Definition {
        /// Each problem, naming the task or schedule and the fix.
        problems: Vec<String>,
    },
    /// The database could not be reached, or a statement failed.
    #[error(transparent)]
    Database(DatabaseError),
    /// The schema has a breaking migration newer than this engine knows.
    #[error(
        "the database's downbeat schema is at version {found}, which this engine (schema {known}) cannot use; deploy a newer build"
    )]
    NewerSchema {
        /// The database's schema version.
        found: i32,
        /// The newest schema version this engine knows.
        known: i32,
    },
    /// The schema was made by downbeat 0.2 or older, which this version cannot upgrade.
    #[error(
        "the database's downbeat schema was made by downbeat 0.2 or older, which this version cannot upgrade; once its runs and history may go, drop the `downbeat` schema and migrate again"
    )]
    ReplacedSchema,
    /// The definition leaves migrating to a separate step, and the schema lacks a migration this
    /// engine knows; `found` is 0 when there is no schema yet.
    #[error(
        "the database's downbeat schema is at version {found}, but this engine needs version {known}; the definition leaves migrating to a separate step, so run `<binary> migrate` (or downbeat::migrate) first"
    )]
    OlderSchema {
        /// The database's schema version.
        found: i32,
        /// The schema version this engine needs.
        known: i32,
    },
    /// The task is not in this definition.
    #[error("there is no task named {0}")]
    UnknownTask(String),
    /// The input could not be written as JSON, or does not fit the task.
    #[error("{message}")]
    Input {
        /// What is wrong with the input.
        message: String,
        /// The JSON encoder's error, when the input could not be written as JSON.
        #[source]
        source: Option<serde_json::Error>,
    },
    /// The start, or connecting, was refused for a reason the variants above do not name, such as
    /// a task that is off in this deployment, or an [`crate::InAppClient`] connecting inside a
    /// task; nothing was created.
    #[error("{0}")]
    Refused(String),
    /// A task's `dates` rule failed, so the date of its run could not be chosen.
    #[error("the date of a run of {task} could not be chosen: {error}")]
    Dates {
        /// The task.
        task: String,
        /// How its rule failed.
        error: String,
    },
}

impl Error {
    /// The database could not be reached, or a statement failed.
    pub(crate) fn database(error: sqlx::Error) -> Error {
        Error::Database(DatabaseError(error))
    }

    /// The input does not fit the task.
    pub(crate) fn input(message: impl Into<String>) -> Error {
        Error::Input { message: message.into(), source: None }
    }
}

/// Why the database could not be reached, or a statement failed. The database library's own error
/// is its [`source`](std::error::Error::source), so this crate can change that library without
/// breaking callers.
#[derive(Debug)]
pub struct DatabaseError(pub(crate) sqlx::Error);

impl std::fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for DatabaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}
