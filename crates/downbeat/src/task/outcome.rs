//! How a task function ends: `Ok(output)`, `skip(…)`, `not_ready(…)`, `fail(…)`, `fail_without_retry(…)` or an error.

/// The result a task function returns. `?` works on any standard error, an `anyhow::Error`, a
/// `String` and a `&str`.
pub type TaskResult<T> = std::result::Result<T, TaskError>;

/// Why a task function did not return an output.
///
/// Built by `?` from any error that converts into `Box<dyn Error + Send + Sync>`, or by [`skip`],
/// [`not_ready`] and [`fail_without_retry`]. Its text is [`TaskError::message`]: for an error from `?`, the error
/// and each of its `source()` causes, joined with `: `. It does not implement `Display` or `Error`
/// itself: then it would be one of the errors `?` converts, and that conversion would clash with
/// the standard library's `From<T> for T` (`anyhow::Error` makes the same trade-off).
#[derive(Debug)]
pub struct TaskError(pub(crate) TaskEnding);

impl TaskError {
    /// What it says, as a run's reason would put it: the error, or why the run skips or waits.
    pub fn message(&self) -> &str {
        match &self.0 {
            TaskEnding::Skip(text)
            | TaskEnding::NotReady(text)
            | TaskEnding::Fail(text)
            | TaskEnding::Error(text)
            | TaskEnding::BadInput(text)
            | TaskEnding::ProgramFailed { message: text, .. } => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskEnding {
    Skip(String),
    NotReady(String),
    /// `fail_without_retry(…)`: a failure that is never tried again.
    Fail(String),
    Error(String),
    /// The input did not decode into the task's type.
    BadInput(String),
    /// A program step exited with a failure status: stored as `exit_code` or `signal`, with the end
    /// of its standard error.
    ProgramFailed {
        message: String,
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

/// The error and each of its `source()` causes, joined with `: `. A cause the text already ends
/// with is not repeated, as when an error's message includes its source's.
fn reason_text(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> String {
    let error: Box<dyn std::error::Error + Send + Sync> = reason.into();
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(source) = cause {
        let said = source.to_string();
        if !text.ends_with(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        cause = source.source();
    }
    text
}

impl<E: Into<Box<dyn std::error::Error + Send + Sync>>> From<E> for TaskError {
    fn from(error: E) -> Self {
        TaskError(TaskEnding::Error(reason_text(error)))
    }
}

impl TaskError {
    /// How the run would end if the function returned this error, such as a program step's
    /// `not_ready`, so task code can handle one ending and return the others. An error or a
    /// program step's failure reads as `Failed` here; returned after the run was asked to stop, the
    /// stop decides instead ([`Outcome::Stopped`]).
    pub fn outcome(&self) -> Outcome<()> {
        match &self.0 {
            TaskEnding::Skip(reason) => Outcome::Skipped(reason.clone()),
            TaskEnding::NotReady(reason) => Outcome::NotReady(reason.clone()),
            TaskEnding::Fail(_) | TaskEnding::Error(_) | TaskEnding::BadInput(_) | TaskEnding::ProgramFailed { .. } => {
                Outcome::Failed(self.message().to_owned())
            }
        }
    }

    /// Whether a run asked to stop reads this as the stop's doing: an error, or a program step's
    /// failure. `fail_without_retry(…)` is the function's own decision.
    pub(crate) fn may_be_the_stop(&self) -> bool {
        match self.0 {
            TaskEnding::Error(_) | TaskEnding::ProgramFailed { .. } => true,
            TaskEnding::Skip(_) | TaskEnding::NotReady(_) | TaskEnding::Fail(_) | TaskEnding::BadInput(_) => false,
        }
    }
}

/// End the run as skipped: there is nothing to do. Nothing that follows success runs.
pub fn skip<T>(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> TaskResult<T> {
    Err(TaskError(TaskEnding::Skip(reason_text(reason))))
}

/// Send the run back to the queue: what it needs is not there yet. It is called again after the
/// task's `if_not_ready_wait`, or, for a run a scheduled time can join, at the task's next scheduled
/// time with `if_not_ready_wait_for_next_scheduled_time`, without spending an attempt. From the task's
/// `ready_by` time for the run's date, a call that says so fails the run instead. A run that
/// still waits when it expires (the task's `start_within`, or its schedule's window) ends
/// `expired`.
pub fn not_ready<T>(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> TaskResult<T> {
    Err(TaskError(TaskEnding::NotReady(reason_text(reason))))
}

/// End the run as failed, the same as returning the error with `?`: it is tried again as the
/// task's `retries` and `retry_on` say, and after the run was asked to stop, the stop decides.
pub fn fail<T>(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> TaskResult<T> {
    Err(TaskError::from(reason))
}

/// End the run as failed, without another attempt, whatever the task's `retries` and `retry_on`
/// say: retrying cannot help. Children linked with `.after` do not start.
pub fn fail_without_retry<T>(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> TaskResult<T> {
    Err(TaskError(TaskEnding::Fail(reason_text(reason))))
}

/// What a call of a task function produced, as seen by a test.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome<T> {
    /// The call returned this value.
    Succeeded(T),
    /// The call skipped the run, for this reason.
    Skipped(String),
    /// The call said the run is not ready yet, for this reason.
    NotReady(String),
    /// The call failed, with this error text.
    Failed(String),
    /// The call failed after its run was asked to stop, with this error text: the stop decides how
    /// the run ends (back to the queue at a shutdown, `timeout`, or `cancelled`). A test run is
    /// asked to stop by [`TestRun::already_asked_to_stop`](crate::testing::TestRun::already_asked_to_stop),
    /// or by a program step given `Outcome::Stopped`.
    Stopped(String),
}

impl<T> From<TaskResult<T>> for Outcome<T> {
    fn from(result: TaskResult<T>) -> Self {
        match result {
            Ok(output) => Outcome::Succeeded(output),
            Err(TaskError(TaskEnding::Skip(reason))) => Outcome::Skipped(reason),
            Err(TaskError(TaskEnding::NotReady(reason))) => Outcome::NotReady(reason),
            Err(TaskError(
                TaskEnding::Fail(error)
                | TaskEnding::Error(error)
                | TaskEnding::BadInput(error)
                | TaskEnding::ProgramFailed { message: error, .. },
            )) => Outcome::Failed(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_error_says_what_it_carries() {
        let from_question_mark: TaskError = std::io::Error::other("disk full").into();
        assert_eq!(from_question_mark.message(), "disk full");
        assert_eq!(skip::<()>("nothing to do").unwrap_err().message(), "nothing to do");
    }

    /// An error that names its cause only through `source()`, as most libraries' errors do.
    #[derive(Debug)]
    struct Wrapping(std::io::Error);
    impl std::fmt::Display for Wrapping {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("the ledger could not be read")
        }
    }
    impl std::error::Error for Wrapping {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    fn fails() -> TaskResult<()> {
        Err(Wrapping(std::io::Error::other("disk full")))?;
        Ok(())
    }

    #[test]
    fn question_mark_keeps_the_whole_source_chain() {
        assert_eq!(Outcome::from(fails()), Outcome::Failed("the ledger could not be read: disk full".into()));
    }

    /// An error that names its cause in its own text and through `source()`, as thiserror's
    /// `"…: {0}"` with `#[from]` does.
    #[derive(Debug, thiserror::Error)]
    #[error("the ledger could not be read: {0}")]
    struct NamesItsCause(#[from] std::io::Error);

    #[test]
    fn a_cause_already_in_the_text_is_not_repeated() {
        fn fails() -> TaskResult<()> {
            Err(NamesItsCause::from(std::io::Error::other("disk full")))?
        }
        assert_eq!(fails().unwrap_err().message(), "the ledger could not be read: disk full");
    }

    #[test]
    fn question_mark_works_on_text() {
        fn from_string() -> TaskResult<()> {
            Err(String::from("an owned message"))?
        }
        fn from_str() -> TaskResult<()> {
            Err("a fixed message")?
        }
        assert_eq!(from_string().unwrap_err().message(), "an owned message");
        assert_eq!(from_str().unwrap_err().message(), "a fixed message");
    }

    #[test]
    fn fail_carries_its_reason_and_an_error_tells_its_outcome() {
        assert_eq!(Outcome::from(fail_without_retry::<()>("closed")), Outcome::Failed("closed".into()));
        assert_eq!(fail_without_retry::<()>("closed").unwrap_err().outcome(), Outcome::Failed("closed".into()));
        assert_eq!(not_ready::<()>("later").unwrap_err().outcome(), Outcome::NotReady("later".into()));
        assert_eq!(skip::<()>("nothing").unwrap_err().outcome(), Outcome::Skipped("nothing".into()));
        assert_eq!(TaskError::from("broke").outcome(), Outcome::Failed("broke".into()));
    }

    #[test]
    fn an_ending_keeps_an_errors_causes() {
        let error = || Wrapping(std::io::Error::other("disk full"));
        let said = "the ledger could not be read: disk full";
        assert_eq!(Outcome::from(not_ready::<()>(error())), Outcome::NotReady(said.into()));
        assert_eq!(Outcome::from(skip::<()>(error())), Outcome::Skipped(said.into()));
    }

    #[test]
    fn an_ending_with_a_message_reads_as_today() {
        assert_eq!(Outcome::from(skip::<()>(String::from("nothing"))), Outcome::Skipped("nothing".into()));
        assert_eq!(Outcome::from(not_ready::<()>("later")), Outcome::NotReady("later".into()));
        assert_eq!(Outcome::from(fail_without_retry::<()>("closed")), Outcome::Failed("closed".into()));
        assert_eq!(Outcome::from(fail::<()>("broke")), Outcome::Failed("broke".into()));
    }

    #[test]
    fn fail_is_an_ordinary_failure() {
        let error = fail::<()>("broke").unwrap_err();
        assert_eq!(error.outcome(), Outcome::Failed("broke".into()));
        assert!(error.may_be_the_stop());
    }

    #[test]
    fn skip_and_not_ready_carry_their_reason() {
        assert_eq!(Outcome::from(skip::<()>("nothing")), Outcome::Skipped("nothing".into()));
        assert_eq!(Outcome::from(not_ready::<()>("later")), Outcome::NotReady("later".into()));
    }
}
