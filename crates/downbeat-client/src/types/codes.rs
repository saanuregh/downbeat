//! The closed sets of words the RPC answers with: statuses, kinds, reason codes and error codes.
//!
//! Each is written in JSON as the same text as before (`"failed"`, `"not_ready"`), and each has an
//! `Unknown` variant that a value added by a newer server decodes as, so an older client still
//! reads the answer. Reading a word from text with [`str::parse`] is strict instead: a word outside
//! the set, `unknown` included, is an [`UnknownWord`]. The server reads its query parameters
//! that way; a stored word it does not know reads as `Unknown`, as a newer server may have
//! written it.

use std::borrow::Cow;

use serde::{Deserialize, Deserializer, Serialize};

use super::PauseKind;

/// A word that is not in its set, read with [`str::parse`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{word}` is not a {}; expected one of {}", spoken(.set), quoted(.expected))]
pub struct UnknownWord {
    /// The set's name, such as `RunStatus`.
    pub set: &'static str,
    /// The word that was read.
    pub word: String,
    /// The set's words.
    pub expected: &'static [&'static str],
}

/// A set's name as people say it: `RunStatus` as "run status".
fn spoken(set: &str) -> String {
    let mut words = String::with_capacity(set.len() + 4);
    for (index, letter) in set.chars().enumerate() {
        if letter.is_ascii_uppercase() && index > 0 {
            words.push(' ');
        }
        words.push(letter.to_ascii_lowercase());
    }
    words
}

fn quoted(words: &[&str]) -> String {
    words.iter().map(|word| format!("`{word}`")).collect::<Vec<_>>().join(", ")
}

/// A closed set of words, for reading one strictly.
pub(crate) trait Word: std::str::FromStr<Err = UnknownWord> {
    const WORDS: &'static [&'static str];
}

/// Reads a word strictly, for a field whose unknown word must be refused: the error names the
/// set's words as serde's own `unknown variant` error does.
pub(crate) fn strict<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<T, D::Error> {
    let text = Cow::<str>::deserialize(deserializer)?;
    text.parse().map_err(|_| serde::de::Error::unknown_variant(&text, T::WORDS))
}

/// [`strict`] for an optional field; give the field `#[serde(default)]` as well.
pub(crate) fn strict_option<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<Option<T>, D::Error> {
    strict(deserializer).map(Some)
}

/// Declares a closed set of words: the enum, its text, its strict reading from text, and, with the
/// `sqlx` feature, its column type in Postgres. A variant may add older words after `|`, which
/// reading from text also accepts but nothing writes.
macro_rules! words {
    ($(#[doc = $doc:literal])* $name:ident { $($(#[doc = $variant_doc:literal])* $variant:ident => $text:literal $(| $older:literal)*,)* }) => {
        $(#[doc = $doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(
                $(#[doc = $variant_doc])*
                #[serde(rename = $text)]
                $variant,
            )*
            /// A word a newer server sent that this version does not know.
            #[default]
            #[serde(other, rename = "unknown")]
            Unknown,
        }

        impl $name {
            /// Every word of the set this version knows, in order; never `Unknown`.
            pub const ALL: &'static [$name] = &[$($name::$variant,)*];

            /// The word, as the RPC writes it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)*
                    $name::Unknown => "unknown",
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = UnknownWord;

            /// Reads the word strictly: one outside the set, `unknown` included, is an error.
            fn from_str(text: &str) -> Result<Self, UnknownWord> {
                match text {
                    $($text $(| $older)* => Ok($name::$variant),)*
                    _ => Err(UnknownWord { set: stringify!($name), word: text.to_owned(), expected: <$name as Word>::WORDS }),
                }
            }
        }

        impl Word for $name {
            const WORDS: &'static [&'static str] = &[$($text,)*];
        }

        // Stored as text and written with `as_str`; `Unknown` is never written. A stored word
        // outside the set reads as `Unknown`, not as an error: during a rolling deploy an older
        // node reads rows a newer one wrote, and one new reason word must not fail a whole list.
        #[cfg(feature = "sqlx")]
        impl sqlx::Type<sqlx::Postgres> for $name {
            fn type_info() -> sqlx::postgres::PgTypeInfo {
                <&str as sqlx::Type<sqlx::Postgres>>::type_info()
            }

            fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                <&str as sqlx::Type<sqlx::Postgres>>::compatible(ty)
            }
        }

        #[cfg(feature = "sqlx")]
        impl sqlx::postgres::PgHasArrayType for $name {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo {
                <&str as sqlx::postgres::PgHasArrayType>::array_type_info()
            }

            fn array_compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                <&str as sqlx::postgres::PgHasArrayType>::array_compatible(ty)
            }
        }

        #[cfg(feature = "sqlx")]
        impl sqlx::Encode<'_, sqlx::Postgres> for $name {
            fn encode_by_ref(
                &self,
                buf: &mut sqlx::postgres::PgArgumentBuffer,
            ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                if *self == $name::Unknown {
                    return Err(concat!("`", stringify!($name), "::Unknown` is never stored").into());
                }
                <&str as sqlx::Encode<sqlx::Postgres>>::encode(self.as_str(), buf)
            }
        }

        #[cfg(feature = "sqlx")]
        impl<'r> sqlx::Decode<'r, sqlx::Postgres> for $name {
            fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
                Ok(<&str as sqlx::Decode<sqlx::Postgres>>::decode(value)?.parse().unwrap_or($name::Unknown))
            }
        }
    };
}

words! {
    /// Where a run is: waiting, executing, or how it ended.
    RunStatus {
        /// Waiting to be claimed; `queued_because` says why.
        Queued => "queued",
        /// Claimed by a worker: being prepared, or its function is running.
        Running => "running",
        /// The function returned an output, or a person marked the run as succeeded.
        Succeeded => "succeeded",
        /// It did not do its work; `skipped_because` says why.
        Skipped => "skipped",
        /// It failed for good; `failed_because` says how.
        Failed => "failed",
        /// Someone cancelled it, or its chain or backfill.
        Cancelled => "cancelled",
        /// It did not start in time: its occurrence expired before it started, or its date's
        /// latest start (`not_after`) passed before a call of it.
        Expired => "expired",
    }
}

words! {
    /// What started a run.
    StartedBy {
        /// A schedule's occurrence.
        Schedule => "schedule",
        /// A link from a parent run in the same chain.
        Link => "link",
        /// A person, through a caller acting for them.
        Person => "person",
        /// A client: a caller acting for itself, or `InAppClient`.
        Client => "client",
        /// A backfill.
        Backfill => "backfill",
        /// Another job, through `run.start`.
        Job => "job",
    }
}

words! {
    /// Where a calendar occurrence's times came from.
    CalendarSource {
        /// The schedule's own times.
        Normal => "normal",
        /// A day rule moved them.
        Rule => "rule",
    }
}

words! {
    /// Why a queued run is not running.
    QueuedBecause {
        /// Due, and waiting for a free slot on its queue.
        NoFreeWorker => "no_free_worker",
        /// Another run holds its turn: the same work, `one_at_a_time` or `one_per`.
        WaitingTurn => "waiting_turn",
        /// Its job or queue is paused, or everything is.
        Paused => "paused",
        /// A need written with `.or_wait()` is not met yet.
        NeedNotMet => "need_not_met",
        /// The function returned `not_ready`, or the program exited with status 75.
        NotReady => "not_ready",
        /// A call failed, and the next attempt waits for its backoff.
        BackingOff => "backing_off",
        /// Its `not_before` time, or its date's `not_before` rule, has not come yet.
        ScheduledLater => "scheduled_later",
    }
}

impl QueuedBecause {
    /// The reasons whose run waits on a check that "check now" can bring forward: it was not
    /// ready, a need was not met, or its next attempt.
    pub const WAITING_ON_A_CHECK: &'static [QueuedBecause] =
        &[QueuedBecause::NotReady, QueuedBecause::NeedNotMet, QueuedBecause::BackingOff];

    /// Whether "check now" applies to a queued run waiting for this reason.
    pub fn waits_on_a_check(self) -> bool {
        QueuedBecause::WAITING_ON_A_CHECK.contains(&self)
    }
}

words! {
    /// Why a run was skipped.
    SkippedBecause {
        /// The function returned `skip(…)`, or the program exited with status 76.
        JobSkipped => "job_skipped",
        /// An `only_if` condition was false.
        ConditionFalse => "condition_false",
        /// A need that does not wait was not met.
        NeedNotMet => "need_not_met",
        /// `if_changed`: the input equals the input of the job's last success.
        InputUnchanged => "input_unchanged",
        /// A `latest_date_only` job's run for a date older than the latest.
        NotLatestDate => "not_latest_date",
        /// A run for a date that is not one of its job's: the job's `dates` rule turns it off.
        DateOff => "date_off",
    }
}

words! {
    /// How a run failed.
    FailedBecause {
        /// The function returned an error, or a program could not be started.
        Error => "error",
        /// The function, or code the worker called for the run, panicked.
        Panic => "panic",
        /// The child process died without the worker killing it, or its worker was lost.
        Crash => "crash",
        /// The worker killed the run above the job's `max_memory`.
        OutOfMemory => "out_of_memory",
        /// The run went past its timeout.
        Timeout => "timeout",
        /// A program exited with a status other than 0, 75 or 76.
        ExitCode => "exit_code",
        /// A program was killed by a signal the worker did not send.
        Signal => "signal",
        /// The input or a link's data did not fit, or a program's argument looked like an option.
        BadInput => "bad_input",
        /// A program's output was not JSON or did not fit its type: a program job's or a program step's.
        BadOutput => "bad_output",
        /// The output was over 64 KiB.
        OutputTooLarge => "output_too_large",
        /// The function returned `fail(…)`: never tried again.
        JobFailed => "job_failed",
        /// A need written with `.or_fail()` was not met.
        NeedNotMet => "need_not_met",
        /// Still queued `give_up_after` after it was created and due.
        GaveUp => "gave_up",
        /// No running worker has had the job in its build for an hour.
        JobNotRegistered => "job_not_registered",
    }
}

words! {
    /// How one call of a run's function ended.
    CallEnded {
        /// The call returned an output.
        Succeeded => "succeeded",
        /// The call skipped the run.
        Skipped => "skipped",
        /// The call said the run is not ready yet.
        NotReady => "not_ready",
        /// The run was cancelled during the call.
        Cancelled => "cancelled",
        /// A worker's shutdown interrupted the call.
        Interrupted => "interrupted",
        /// The worker stopped renewing its lease during the call.
        WorkerLost => "worker_lost",
        /// As [`FailedBecause::Error`].
        Error => "error",
        /// As [`FailedBecause::Panic`].
        Panic => "panic",
        /// As [`FailedBecause::Crash`].
        Crash => "crash",
        /// As [`FailedBecause::OutOfMemory`].
        OutOfMemory => "out_of_memory",
        /// As [`FailedBecause::Timeout`].
        Timeout => "timeout",
        /// As [`FailedBecause::ExitCode`].
        ExitCode => "exit_code",
        /// As [`FailedBecause::Signal`].
        Signal => "signal",
        /// As [`FailedBecause::BadInput`].
        BadInput => "bad_input",
        /// As [`FailedBecause::BadOutput`].
        BadOutput => "bad_output",
        /// As [`FailedBecause::OutputTooLarge`].
        OutputTooLarge => "output_too_large",
        /// As [`FailedBecause::JobFailed`].
        JobFailed => "job_failed",
    }
}

words! {
    /// What a job runs.
    JobKind {
        /// A Rust function, `#[job]`.
        Function => "function",
        /// A program, `#[program]`.
        Program => "program" | "command",
    }
}

words! {
    /// Where one date of a dated job stands: its latest run's outcome, or why it has none.
    DateState {
        /// Its latest run succeeded.
        Succeeded => "succeeded",
        /// Its latest run failed.
        Failed => "failed",
        /// A date of the job with no run that did or decided its work (a cancelled or expired one
        /// counts as none).
        Missing => "missing",
        /// Its latest run was skipped (a condition, `if_changed`, or the job itself said so).
        Skipped => "skipped",
        /// A run for the date is running.
        Running => "running",
        /// A run for the date is queued.
        Queued => "queued",
        /// Not one of the job's dates: its `dates` rule turns it off.
        Off => "off",
    }
}

words! {
    /// Where a backfill is.
    BackfillState {
        /// It is working through its dates.
        Running => "running",
        /// Every date has run.
        Done => "done",
        /// A date's run failed and it stops at a failure, or a date's run could not be started.
        Failed => "failed",
        /// Someone cancelled it.
        Cancelled => "cancelled",
    }
}

words! {
    /// What kind of error a call failed with, as an RPC error answer's `data.code` says it.
    ErrorCode {
        /// The call's params are not valid for it.
        BadRequest => "bad_request",
        /// The caller's key is missing or not valid.
        Unauthenticated => "unauthenticated",
        /// What the call names does not exist.
        NotFound => "not_found",
        /// What the call names is not in a state the call can act on, such as a job that exists
        /// only in other environments than the server's.
        Conflict => "conflict",
        /// The request is larger than the server accepts.
        TooLarge => "too_large",
        /// An input or output does not fit the job's type.
        BadInput => "bad_input",
        /// The server failed; its log says why.
        Internal => "internal",
        /// A day rule, or a `dates`, `not_before` or `not_after` rule, of the product failed: its
        /// value did not load, the input did not fit it, or it panicked. The product's code
        /// failed, not the request.
        RuleFailed => "rule_failed",
        /// The database could not answer just now; try again.
        Database => "database",
    }
}

words! {
    /// How a linked job's parents must have ended for it to start.
    LinkKind {
        /// `.after`: every parent succeeded.
        After => "after",
        /// `.after_ended`: the parent ended in any way.
        AfterAny => "after_any",
    }
}

words! {
    /// What someone did, as the audit trail records it; `event` is one of the engine's own events.
    AuditAction {
        /// Someone started a job, or ran a schedule now.
        Start => "start",
        /// A start that joined the same work, already queued.
        StartJoined => "start_joined",
        /// Paused a schedule.
        PauseSchedule => "pause_schedule",
        /// Paused a job.
        PauseJob => "pause_job",
        /// Paused a queue.
        PauseQueue => "pause_queue",
        /// Paused everything.
        PauseAll => "pause_all",
        /// Resumed a schedule.
        ResumeSchedule => "resume_schedule",
        /// Resumed a job.
        ResumeJob => "resume_job",
        /// Resumed a queue.
        ResumeQueue => "resume_queue",
        /// Resumed everything.
        ResumeAll => "resume_all",
        /// Turned a date of a schedule off.
        AddOverride => "add_override",
        /// Removed a dated override.
        RemoveOverride => "remove_override",
        /// Started a backfill.
        StartBackfill => "start_backfill",
        /// Cancelled a backfill.
        CancelBackfill => "cancel_backfill",
        /// Cancelled a run.
        CancelRun => "cancel_run",
        /// Cancelled a chain.
        CancelChain => "cancel_chain",
        /// Retried a run.
        Retry => "retry",
        /// Marked a failed run as succeeded.
        MarkSucceeded => "mark_succeeded",
        /// Asked for a waiting run to be checked at once.
        CheckNow => "check_now",
        /// One of the engine's own events, in `detail`.
        Event => "event",
    }
}

impl AuditAction {
    /// The pause of this kind: `pause_job` for a job's.
    pub fn pause(kind: PauseKind) -> Self {
        match kind {
            PauseKind::Schedule => AuditAction::PauseSchedule,
            PauseKind::Job => AuditAction::PauseJob,
            PauseKind::Queue => AuditAction::PauseQueue,
            PauseKind::All => AuditAction::PauseAll,
        }
    }

    /// The resume of this kind: `resume_job` for a job's.
    pub fn resume(kind: PauseKind) -> Self {
        match kind {
            PauseKind::Schedule => AuditAction::ResumeSchedule,
            PauseKind::Job => AuditAction::ResumeJob,
            PauseKind::Queue => AuditAction::ResumeQueue,
            PauseKind::All => AuditAction::ResumeAll,
        }
    }
}

words! {
    /// What an override does to a schedule's day. A request refuses a word not in the set.
    OverrideChange {
        /// No occurrences that day.
        Off => "off",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_word_is_written_as_before() {
        assert_eq!(serde_json::to_value(RunStatus::Succeeded).unwrap(), json!("succeeded"));
        assert_eq!(serde_json::to_value(CallEnded::NotReady).unwrap(), json!("not_ready"));
        assert_eq!(serde_json::to_value(CallEnded::WorkerLost).unwrap(), json!("worker_lost"));
        assert_eq!(serde_json::to_value(FailedBecause::OutOfMemory).unwrap(), json!("out_of_memory"));
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("rule_failed")).unwrap(), ErrorCode::RuleFailed);
        assert_eq!(BackfillState::Done.to_string(), "done");
        assert_eq!(serde_json::to_value(AuditAction::pause(PauseKind::All)).unwrap(), json!("pause_all"));
        assert_eq!(AuditAction::resume(PauseKind::Schedule).as_str(), "resume_schedule");
        assert_eq!(serde_json::to_value(LinkKind::AfterAny).unwrap(), json!("after_any"));
        assert_eq!(serde_json::to_value(OverrideChange::Off).unwrap(), json!("off"));
    }

    #[test]
    fn each_known_word_reads_back_from_its_text() {
        for status in RunStatus::ALL {
            assert_eq!(status.as_str().parse::<RunStatus>(), Ok(*status));
            assert_eq!(serde_json::to_value(status).unwrap(), json!(status.as_str()));
        }
        for action in AuditAction::ALL {
            assert_eq!(action.as_str().parse::<AuditAction>(), Ok(*action));
        }
        assert_eq!("scheduled_later".parse(), Ok(QueuedBecause::ScheduledLater));
        assert_eq!("program".parse(), Ok(JobKind::Program));
        assert!(!RunStatus::ALL.contains(&RunStatus::Unknown));
    }

    #[test]
    fn an_older_word_reads_as_its_new_one_and_is_never_written() {
        assert_eq!("command".parse(), Ok(JobKind::Program));
        assert_eq!(JobKind::Program.as_str(), "program");
        assert_eq!(JobKind::WORDS, ["function", "program"]);
    }

    #[test]
    fn parsing_refuses_a_word_outside_the_set() {
        let refused = "faild".parse::<RunStatus>().unwrap_err();
        assert_eq!(refused.word, "faild");
        assert_eq!(
            refused.to_string(),
            "`faild` is not a run status; expected one of `queued`, `running`, `succeeded`, `skipped`, `failed`, \
             `cancelled`, `expired`"
        );
        assert!("unknown".parse::<SkippedBecause>().is_err(), "`unknown` is never stored or sent");
        assert!("Failed".parse::<RunStatus>().is_err());
    }

    #[test]
    fn check_now_applies_to_a_condition_a_need_or_a_backoff() {
        let waiting: Vec<&str> = QueuedBecause::WAITING_ON_A_CHECK.iter().map(|because| because.as_str()).collect();
        assert_eq!(waiting, ["not_ready", "need_not_met", "backing_off"]);
        assert!(!QueuedBecause::Paused.waits_on_a_check());
    }

    #[test]
    fn a_word_from_a_newer_server_reads_as_unknown() {
        assert_eq!(serde_json::from_value::<RunStatus>(json!("paused_forever")).unwrap(), RunStatus::Unknown);
        assert_eq!(serde_json::from_value::<SkippedBecause>(json!("a new reason")).unwrap(), SkippedBecause::Unknown);
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("unknown")).unwrap(), ErrorCode::Unknown);
    }
}
