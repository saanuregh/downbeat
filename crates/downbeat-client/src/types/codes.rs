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

/// A word that is not in its set, read with [`str::parse`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{word}` is not a {}; expected one of {}", spoken(.set), quoted(.expected))]
#[non_exhaustive]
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

/// Reads an optional word strictly, for a field whose unknown word must be refused: the error
/// names the set's words as serde's own `unknown variant` error does. Give the field
/// `#[serde(default)]` as well.
pub(crate) fn strict_option<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<Option<T>, D::Error> {
    let text = Cow::<str>::deserialize(deserializer)?;
    text.parse().map(Some).map_err(|_| serde::de::Error::unknown_variant(&text, T::WORDS))
}

/// Reads a word strictly, for a field whose unknown word must be refused, as [`strict_option`]
/// does for an optional one.
pub(crate) fn strict<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<T, D::Error> {
    let text = Cow::<str>::deserialize(deserializer)?;
    text.parse().map_err(|_| serde::de::Error::unknown_variant(&text, T::WORDS))
}

/// Declares a closed set of words: the enum, its text, its strict reading from text, and, with the
/// `sqlx` feature, its column type in Postgres.
macro_rules! words {
    ($(#[doc = $doc:literal])* $name:ident { $($(#[doc = $variant_doc:literal])* $variant:ident => $text:literal,)* }) => {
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
                    $($text => Ok($name::$variant),)*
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
        /// latest start (its task's `start_by`, or its `finish_by` less one call) passed before a
        /// call of it.
        Expired => "expired",
    }
}

impl RunStatus {
    /// Whether the run has not finished: it is queued or running.
    pub fn is_unfinished(self) -> bool {
        matches!(self, RunStatus::Queued | RunStatus::Running)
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
    }
}

words! {
    /// What a pause holds: one schedule's occurrences, every run of one task or on one queue, or
    /// every run of every task. A request with a word this version does not know is refused.
    PauseKind {
        /// One schedule's occurrences.
        Schedule => "schedule",
        /// Every run of one task.
        Task => "task",
        /// Every run on one queue.
        Queue => "queue",
        /// Every run of every task; its name is [`PauseKind::EVERYTHING`].
        All => "all",
    }
}

impl PauseKind {
    /// The name the pause of everything is listed and stored under.
    pub const EVERYTHING: &'static str = "all";
}

words! {
    /// Why a queued run is not running.
    QueuedBecause {
        /// Due, and waiting for a free slot on its queue.
        NoFreeWorker => "no_free_worker",
        /// Another run holds its turn: the same work or `one_at_a_time_per`.
        WaitingTurn => "waiting_turn",
        /// Its task or queue is paused, or everything is.
        Paused => "paused",
        /// The function returned `not_ready`, or the program exited with status 75.
        NotReady => "not_ready",
        /// A call failed, and the next attempt waits for its `retry_after`.
        BackingOff => "backing_off",
        /// Its `wait_until` time, or its date's `not_before` by its task, has not come yet.
        ScheduledLater => "scheduled_later",
        /// It waits for another task to succeed for its date (`.waits_for`); its function has not
        /// been called. A version before 0.4.0 reads it as `Unknown`.
        WaitingForTask => "waiting_for_task",
    }
}

impl QueuedBecause {
    /// The reasons whose run waits on a check that "check now" can bring forward: it was not
    /// ready, its next attempt, or its next look at the tasks it waits for.
    pub const WAITING_ON_A_CHECK: &'static [QueuedBecause] =
        &[QueuedBecause::NotReady, QueuedBecause::BackingOff, QueuedBecause::WaitingForTask];

    /// Whether "check now" applies to a queued run waiting for this reason.
    pub fn waits_on_a_check(self) -> bool {
        QueuedBecause::WAITING_ON_A_CHECK.contains(&self)
    }
}

words! {
    /// Why a run was skipped.
    SkippedBecause {
        /// The function returned `skip(…)`, or the program exited with status 76.
        TaskSkipped => "task_skipped",
        /// The task's `accepts` rule did not accept the run's input.
        NotAccepted => "not_accepted",
        /// A need was not met; or, in a backfill, a run waited for a task that nothing left in the
        /// backfill will run for its date.
        NeedNotMet => "need_not_met",
        /// A link's `.when_changed()`: the parents handed over what they handed over behind the
        /// task's last success through that link for the date.
        ParentOutputUnchanged => "parent_output_unchanged",
        /// A `latest_date_only` task's run for a date older than the latest.
        NotLatestDate => "not_latest_date",
        /// A run for a date that is not one of its task's: the task's `dates` rule turns it off.
        DateOff => "date_off",
        /// A linked run whose link's `.when` rule was false for what its parents handed over.
        LinkNotTaken => "link_not_taken",
        /// A run of a schedule with `.unless_already_done()` whose work had already succeeded for its date.
        AlreadyDone => "already_done",
        /// A run that waited for another task, which a newer hand-over through the same link's
        /// `.when_changed()` replaced. A version before 0.4.0 reads it as `Unknown`.
        Replaced => "replaced",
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
        /// The run went past its timeout.
        Timeout => "timeout",
        /// A program exited with a status other than 0, 75 or 76.
        ExitCode => "exit_code",
        /// A program was killed by a signal the worker did not send.
        Signal => "signal",
        /// The input or a link's data did not fit, or a program's argument looked like an option.
        BadInput => "bad_input",
        /// A task function's output was over 64 KiB.
        OutputTooLarge => "output_too_large",
        /// The function returned `fail_without_retry(…)`: never tried again.
        TaskFailed => "task_failed",
        /// The function said `not_ready` in a call that began at or after its task's `ready_by`
        /// time for the run's date.
        NotReady => "not_ready",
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
        /// As [`FailedBecause::Timeout`].
        Timeout => "timeout",
        /// As [`FailedBecause::ExitCode`].
        ExitCode => "exit_code",
        /// As [`FailedBecause::Signal`].
        Signal => "signal",
        /// As [`FailedBecause::BadInput`].
        BadInput => "bad_input",
        /// As [`FailedBecause::OutputTooLarge`].
        OutputTooLarge => "output_too_large",
        /// As [`FailedBecause::TaskFailed`].
        TaskFailed => "task_failed",
    }
}

words! {
    /// Where one date of a task stands: its latest run's outcome, or why it has none.
    DateState {
        /// Its latest run succeeded.
        Succeeded => "succeeded",
        /// Its latest run failed.
        Failed => "failed",
        /// A date of the task with no run that did or decided its work (a cancelled or expired one
        /// counts as none).
        Missing => "missing",
        /// Its latest run was skipped (a condition, such as a link's `.when_changed()`, or the task
        /// itself said so).
        Skipped => "skipped",
        /// A run for the date is running.
        Running => "running",
        /// A run for the date is queued.
        Queued => "queued",
        /// Not one of the task's dates: its `dates` rule turns it off.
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
        /// What the call names is not in a state the call can act on, such as a run that has
        /// already finished.
        Conflict => "conflict",
        /// The request is larger than the server accepts.
        TooLarge => "too_large",
        /// An input or output does not fit the task's type.
        BadInput => "bad_input",
        /// The server failed; its log says why.
        Internal => "internal",
        /// A `dates` rule of the product failed: its value did not load, the input did not fit
        /// it, or it panicked. The product's code failed, not the request.
        RuleFailed => "rule_failed",
        /// The database could not answer just now; try again.
        Database => "database",
    }
}

words! {
    /// What someone did, as the audit trail records it; `event` is one of the engine's own events.
    AuditAction {
        /// Someone started a task, or ran a schedule now.
        Start => "start",
        /// A start that joined the same work, already queued.
        StartJoined => "start_joined",
        /// Paused a schedule, task, queue or everything; `detail` holds the pause's `kind`, and a queue's name
        /// as `queue`.
        Pause => "pause",
        /// Ended a pause; `detail` holds its `kind`, and a queue's name as `queue`.
        Resume => "resume",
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_word_is_written_as_before() {
        assert_eq!(serde_json::to_value(RunStatus::Succeeded).unwrap(), json!("succeeded"));
        assert_eq!(serde_json::to_value(CallEnded::NotReady).unwrap(), json!("not_ready"));
        assert_eq!(serde_json::to_value(CallEnded::WorkerLost).unwrap(), json!("worker_lost"));
        assert_eq!(serde_json::to_value(FailedBecause::OutputTooLarge).unwrap(), json!("output_too_large"));
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("rule_failed")).unwrap(), ErrorCode::RuleFailed);
        assert_eq!(BackfillState::Done.to_string(), "done");
        assert_eq!(serde_json::to_value(AuditAction::Pause).unwrap(), json!("pause"));
        assert_eq!(AuditAction::Resume.as_str(), "resume");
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
        assert_eq!("not_ready".parse(), Ok(FailedBecause::NotReady));
        assert!(!RunStatus::ALL.contains(&RunStatus::Unknown));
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
    fn check_now_applies_to_a_condition_or_a_backoff() {
        let waiting: Vec<&str> = QueuedBecause::WAITING_ON_A_CHECK.iter().map(|because| because.as_str()).collect();
        assert_eq!(waiting, ["not_ready", "backing_off", "waiting_for_task"]);
        assert!(!QueuedBecause::Paused.waits_on_a_check());
    }

    #[test]
    fn a_word_from_a_newer_server_reads_as_unknown() {
        assert_eq!(serde_json::from_value::<RunStatus>(json!("paused_forever")).unwrap(), RunStatus::Unknown);
        assert_eq!(serde_json::from_value::<SkippedBecause>(json!("a new reason")).unwrap(), SkippedBecause::Unknown);
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("unknown")).unwrap(), ErrorCode::Unknown);
    }

    /// The sets as 0.3.1 knew them, before the words a task wait added.
    #[allow(dead_code, unreachable_pub, reason = "only reading 0.3.1's words is used")]
    mod older {
        use super::super::{Deserialize, Serialize, UnknownWord, Word};

        words! {
            /// `QueuedBecause` in 0.3.1.
            QueuedBecause {
                /// Due.
                NoFreeWorker => "no_free_worker",
                /// Its turn.
                WaitingTurn => "waiting_turn",
                /// Paused.
                Paused => "paused",
                /// Not ready.
                NotReady => "not_ready",
                /// Backing off.
                BackingOff => "backing_off",
                /// Later.
                ScheduledLater => "scheduled_later",
            }
        }

        words! {
            /// `SkippedBecause` in 0.3.1.
            SkippedBecause {
                /// Skipped by the task.
                TaskSkipped => "task_skipped",
                /// Not accepted.
                NotAccepted => "not_accepted",
                /// A need.
                NeedNotMet => "need_not_met",
                /// Unchanged.
                ParentOutputUnchanged => "parent_output_unchanged",
                /// Not the latest.
                NotLatestDate => "not_latest_date",
                /// Off.
                DateOff => "date_off",
                /// Not taken.
                LinkNotTaken => "link_not_taken",
                /// Done.
                AlreadyDone => "already_done",
            }
        }
    }

    #[test]
    fn an_older_client_reads_the_new_words_as_unknown() {
        let waiting = serde_json::to_value(QueuedBecause::WaitingForTask).unwrap();
        let replaced = serde_json::to_value(SkippedBecause::Replaced).unwrap();
        assert_eq!((&waiting, &replaced), (&json!("waiting_for_task"), &json!("replaced")));
        assert_eq!(serde_json::from_value::<older::QueuedBecause>(waiting).unwrap(), older::QueuedBecause::Unknown);
        assert_eq!(serde_json::from_value::<older::SkippedBecause>(replaced).unwrap(), older::SkippedBecause::Unknown);
        assert_eq!("waiting_for_task".parse(), Ok(QueuedBecause::WaitingForTask));
        assert_eq!("replaced".parse(), Ok(SkippedBecause::Replaced));
    }
}
