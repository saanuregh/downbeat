//! How a job function ends: `Ok(output)`, `skip(…)`, `not_ready(…)`, `fail(…)` or an error.

/// The result a job function returns. `?` works on any standard error, an `anyhow::Error`, a
/// `String` and a `&str`.
pub type JobResult<T> = std::result::Result<T, JobError>;

/// Why a job function did not return an output.
///
/// Built by `?` from any error that converts into `Box<dyn Error + Send + Sync>`, or by [`skip`],
/// [`not_ready`] and [`fail`]. Its text is [`JobError::message`]: for an error from `?`, the error
/// and each of its `source()` causes, joined with `: `. It does not implement `Display` or `Error`
/// itself: then it would be one of the errors `?` converts, and that conversion would clash with
/// the standard library's `From<T> for T` (`anyhow::Error` makes the same trade-off).
#[derive(Debug)]
pub struct JobError(pub(crate) JobEnding);

impl JobError {
    /// What it says, as a run's reason would put it: the error, or why the run skips or waits.
    pub fn message(&self) -> &str {
        match &self.0 {
            JobEnding::Skip(text)
            | JobEnding::NotReady(text)
            | JobEnding::Fail(text)
            | JobEnding::Error(text)
            | JobEnding::BadInput(text)
            | JobEnding::BadOutput(text)
            | JobEnding::StepCancelled(text)
            | JobEnding::ProgramFailed { message: text, .. }
            | JobEnding::OutputTooLarge { message: text, .. } => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JobEnding {
    Skip(String),
    NotReady(String),
    /// `fail(…)`: a failure that is never tried again.
    Fail(String),
    Error(String),
    /// The input did not decode into the job's type.
    BadInput(String),
    /// A program step's output did not decode into the step's type.
    BadOutput(String),
    /// A program step (`run.run_program`) was stopped because the run was asked to stop.
    StepCancelled(String),
    /// A program step exited with a failure status: stored as a program job's failure is.
    ProgramFailed {
        message: String,
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
    /// A program step's output was over the stored value limit, in bytes: fails as a program job's does.
    OutputTooLarge {
        message: String,
        bytes: usize,
    },
}

impl<E: Into<Box<dyn std::error::Error + Send + Sync>>> From<E> for JobError {
    /// The error and each of its `source()` causes, joined with `: `. A cause the text already
    /// ends with is not repeated, as when an error's message includes its source's.
    fn from(error: E) -> Self {
        let error: Box<dyn std::error::Error + Send + Sync> = error.into();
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
        JobError(JobEnding::Error(text))
    }
}

impl JobError {
    /// How the run would end if the function returned this error, such as a program step's
    /// `not_ready`, so job code can handle one ending and return the others.
    pub fn outcome(&self) -> Outcome<()> {
        match &self.0 {
            JobEnding::Skip(reason) => Outcome::Skipped(reason.clone()),
            JobEnding::NotReady(reason) => Outcome::NotReady(reason.clone()),
            JobEnding::Fail(_)
            | JobEnding::Error(_)
            | JobEnding::BadInput(_)
            | JobEnding::BadOutput(_)
            | JobEnding::StepCancelled(_)
            | JobEnding::ProgramFailed { .. }
            | JobEnding::OutputTooLarge { .. } => Outcome::Failed(self.message().to_owned()),
        }
    }

    /// An error with this message, for when there is no error value to convert.
    pub fn msg(message: impl Into<String>) -> Self {
        JobError(JobEnding::Error(message.into()))
    }
}

/// End the run as skipped: there is nothing to do. Nothing that follows success runs.
pub fn skip<T>(reason: impl Into<String>) -> JobResult<T> {
    Err(JobError(JobEnding::Skip(reason.into())))
}

/// Send the run back to the queue: what it needs is not there yet. It is called again after the
/// job's `recheck_every`, without spending an attempt.
pub fn not_ready<T>(reason: impl Into<String>) -> JobResult<T> {
    Err(JobError(JobEnding::NotReady(reason.into())))
}

/// End the run as failed, without another attempt, whatever the job's `attempts` and `retry_on`
/// say: retrying cannot help. Children linked with `.after_ended` start.
pub fn fail<T>(reason: impl Into<String>) -> JobResult<T> {
    Err(JobError(JobEnding::Fail(reason.into())))
}

/// What a call of a job function produced, as seen by a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome<T> {
    /// The call returned this value.
    Succeeded(T),
    /// The call skipped the run, for this reason.
    Skipped(String),
    /// The call said the run is not ready yet, for this reason.
    NotReady(String),
    /// The call failed, with this error text.
    Failed(String),
}

impl<T> From<JobResult<T>> for Outcome<T> {
    fn from(result: JobResult<T>) -> Self {
        match result {
            Ok(output) => Outcome::Succeeded(output),
            Err(JobError(JobEnding::Skip(reason))) => Outcome::Skipped(reason),
            Err(JobError(JobEnding::NotReady(reason))) => Outcome::NotReady(reason),
            Err(JobError(
                JobEnding::Fail(error)
                | JobEnding::Error(error)
                | JobEnding::BadInput(error)
                | JobEnding::BadOutput(error)
                | JobEnding::StepCancelled(error)
                | JobEnding::ProgramFailed { message: error, .. }
                | JobEnding::OutputTooLarge { message: error, .. },
            )) => Outcome::Failed(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_error_says_what_it_carries() {
        let from_question_mark: JobError = std::io::Error::other("disk full").into();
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

    fn fails() -> JobResult<()> {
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
        fn fails() -> JobResult<()> {
            Err(NamesItsCause::from(std::io::Error::other("disk full")))?
        }
        assert_eq!(fails().unwrap_err().message(), "the ledger could not be read: disk full");
    }

    #[test]
    fn question_mark_works_on_text() {
        fn from_string() -> JobResult<()> {
            Err(String::from("an owned message"))?
        }
        fn from_str() -> JobResult<()> {
            Err("a fixed message")?
        }
        assert_eq!(from_string().unwrap_err().message(), "an owned message");
        assert_eq!(from_str().unwrap_err().message(), "a fixed message");
    }

    #[test]
    fn fail_carries_its_reason_and_an_error_tells_its_outcome() {
        assert_eq!(Outcome::from(fail::<()>("closed")), Outcome::Failed("closed".into()));
        assert_eq!(fail::<()>("closed").unwrap_err().outcome(), Outcome::Failed("closed".into()));
        assert_eq!(not_ready::<()>("later").unwrap_err().outcome(), Outcome::NotReady("later".into()));
        assert_eq!(skip::<()>("nothing").unwrap_err().outcome(), Outcome::Skipped("nothing".into()));
        assert_eq!(JobError::msg("broke").outcome(), Outcome::Failed("broke".into()));
    }

    #[test]
    fn skip_and_not_ready_carry_their_reason() {
        assert_eq!(Outcome::from(skip::<()>("nothing")), Outcome::Skipped("nothing".into()));
        assert_eq!(Outcome::from(not_ready::<()>("later")), Outcome::NotReady("later".into()));
    }
}
