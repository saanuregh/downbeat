//! The closed sets of words the API answers with: statuses, kinds, reason codes and error codes.
//!
//! Each is written in JSON as the same text as before (`"failed"`, `"not_ready"`), and each has an
//! `Unknown` variant that a value added by a newer scheduler decodes as, so an older client still
//! reads the answer. Reading a word from text with [`str::parse`] is strict instead: a word outside
//! the set, `unknown` included, is an [`UnknownWord`]. The scheduler reads its query parameters
//! that way; a stored word it does not know reads as `Unknown`, as a newer scheduler may have
//! written it.

use std::borrow::Cow;

use serde::{Deserialize, Deserializer, Serialize};

use super::PauseKind;

/// A word that is not in its set, read with [`str::parse`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{word}` is not a {set}; expected one of {}", quoted(.expected))]
pub struct UnknownWord {
    /// The set's name, such as `RunStatus`.
    pub set: &'static str,
    pub word: String,
    /// The set's words.
    pub expected: &'static [&'static str],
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

/// Declares a closed set of words: the enum, its text, its strict reading from text, its column
/// type in Postgres (feature `postgres`) and its TypeScript union (feature `typescript`).
macro_rules! words {
    ($(#[doc = $doc:literal])* $name:ident { $($(#[doc = $variant_doc:literal])* $variant:ident => $text:literal,)* }) => {
        $(#[doc = $doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[non_exhaustive]
        pub enum $name {
            $(
                $(#[doc = $variant_doc])*
                #[serde(rename = $text)]
                $variant,
            )*
            /// A word a newer scheduler sent that this version does not know.
            #[default]
            #[serde(other, rename = "unknown")]
            Unknown,
        }

        impl $name {
            /// Every word of the set this version knows, in order; never `Unknown`.
            pub const ALL: &'static [$name] = &[$($name::$variant,)*];

            /// The word, as the API writes it.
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
        // node reads rows a newer one wrote, and one new reason word must not fail a whole list
        // (decision 72).
        #[cfg(feature = "postgres")]
        impl sqlx::Type<sqlx::Postgres> for $name {
            fn type_info() -> sqlx::postgres::PgTypeInfo {
                <&str as sqlx::Type<sqlx::Postgres>>::type_info()
            }

            fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                <&str as sqlx::Type<sqlx::Postgres>>::compatible(ty)
            }
        }

        #[cfg(feature = "postgres")]
        impl sqlx::postgres::PgHasArrayType for $name {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo {
                <&str as sqlx::postgres::PgHasArrayType>::array_type_info()
            }

            fn array_compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                <&str as sqlx::postgres::PgHasArrayType>::array_compatible(ty)
            }
        }

        #[cfg(feature = "postgres")]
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

        #[cfg(feature = "postgres")]
        impl<'r> sqlx::Decode<'r, sqlx::Postgres> for $name {
            fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
                Ok(<&str as sqlx::Decode<sqlx::Postgres>>::decode(value)?.parse().unwrap_or($name::Unknown))
            }
        }

        // A union of the words for the console's `types.ts`. A field of the answers that holds one
        // is `OrNewer<…>`, any string, so the screens still show a word from a newer scheduler.
        #[cfg(feature = "typescript")]
        impl ts_rs::TS for $name {
            type WithoutGenerics = Self;
            type OptionInnerType = Self;

            fn docs() -> Option<String> {
                let lines: &[&str] = &[$($doc),*];
                (!lines.is_empty()).then(|| {
                    format!("/**\n{} */\n", lines.iter().map(|line| format!(" *{line}\n")).collect::<String>())
                })
            }

            fn ident(_: &ts_rs::Config) -> String {
                stringify!($name).to_owned()
            }

            fn name(_: &ts_rs::Config) -> String {
                concat!("OrNewer<", stringify!($name), ">").to_owned()
            }

            fn inline(cfg: &ts_rs::Config) -> String {
                <Self as ts_rs::TS>::name(cfg)
            }

            fn decl(_: &ts_rs::Config) -> String {
                let words: &[&str] = &[$(concat!("\"", $text, "\"")),*];
                format!("type {} = {};", stringify!($name), words.join(" | "))
            }

            fn decl_concrete(cfg: &ts_rs::Config) -> String {
                <Self as ts_rs::TS>::decl(cfg)
            }
        }
    };
}

words! {
    /// Where a run is: waiting, executing, or how it ended.
    RunStatus {
        Queued => "queued",
        Running => "running",
        Succeeded => "succeeded",
        Skipped => "skipped",
        Failed => "failed",
        Cancelled => "cancelled",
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
        /// A program: a caller acting for itself, or `InAppClient`.
        Program => "program",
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
        NoFreeWorker => "no_free_worker",
        WaitingTurn => "waiting_turn",
        Paused => "paused",
        NeedNotMet => "need_not_met",
        NotReady => "not_ready",
        BackingOff => "backing_off",
        ScheduledLater => "scheduled_later",
    }
}

impl QueuedBecause {
    /// The reasons whose run waits on a check that "check now" can bring forward: its condition,
    /// its need, or its next attempt.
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
        JobSkipped => "job_skipped",
        ConditionFalse => "condition_false",
        NeedNotMet => "need_not_met",
        InputUnchanged => "input_unchanged",
        /// A `latest_date_only` job's run for a date older than the latest.
        NotLatestDate => "not_latest_date",
        /// A run for a date that is not one of its job's: the job's `.dates` rule turns it off.
        DateOff => "date_off",
    }
}

words! {
    /// How a run failed.
    FailedBecause {
        Error => "error",
        Panic => "panic",
        Crash => "crash",
        OutOfMemory => "out_of_memory",
        Timeout => "timeout",
        ExitCode => "exit_code",
        Signal => "signal",
        BadInput => "bad_input",
        OutputTooLarge => "output_too_large",
        NeedNotMet => "need_not_met",
        GaveUp => "gave_up",
        JobNotRegistered => "job_not_registered",
    }
}

words! {
    /// How one call of a run's function ended.
    CallEnded {
        Succeeded => "succeeded",
        Skipped => "skipped",
        NotReady => "not_ready",
        Cancelled => "cancelled",
        Interrupted => "interrupted",
        WorkerLost => "worker_lost",
        Error => "error",
        Panic => "panic",
        Crash => "crash",
        OutOfMemory => "out_of_memory",
        Timeout => "timeout",
        ExitCode => "exit_code",
        Signal => "signal",
        BadInput => "bad_input",
        OutputTooLarge => "output_too_large",
    }
}

words! {
    /// What a job runs.
    JobKind {
        /// A Rust function, `#[job]`.
        Function => "function",
        /// A program, `#[command]`.
        Command => "command",
    }
}

words! {
    /// Where one date of a dated job stands: its latest run's outcome, or why it has none.
    DateState {
        Succeeded => "succeeded",
        Failed => "failed",
        /// A date of the job with no run that did or decided its work (a cancelled or expired one
        /// counts as none).
        Missing => "missing",
        /// Its latest run was skipped (a condition, `if_changed`, or the job itself said so).
        Skipped => "skipped",
        Running => "running",
        Queued => "queued",
        /// Not one of the job's dates: its `.dates` rule turns it off.
        Off => "off",
    }
}

words! {
    /// Where a backfill is.
    BackfillState {
        Running => "running",
        Done => "done",
        Failed => "failed",
        Cancelled => "cancelled",
    }
}

words! {
    /// What kind of error an API answered with.
    ErrorCode {
        BadRequest => "bad_request",
        Unauthorized => "unauthorized",
        Forbidden => "forbidden",
        NotFound => "not_found",
        MethodNotAllowed => "method_not_allowed",
        Conflict => "conflict",
        TooLarge => "too_large",
        BadInput => "bad_input",
        RateLimited => "rate_limited",
        /// Refused for a reason with no code of its own.
        Refused => "refused",
        Internal => "internal",
        /// A day rule, `.dates` or `.not_before` rule of the product failed: its value did not
        /// load, the input did not fit it, or it panicked. The product's code failed, not the
        /// request.
        RuleFailed => "rule_failed",
        /// The database could not answer just now; try again.
        Database => "database",
        /// A console could not reach the scheduler.
        SchedulerUnreachable => "scheduler_unreachable",
    }
}

words! {
    /// How a linked job's parents must have ended for it to start.
    LinkKind {
        /// `.after`: every parent succeeded.
        After => "after",
        /// `.after_any`: the parent ended in any way.
        AfterAny => "after_any",
    }
}

words! {
    /// What someone did, as the audit trail records it; `event` is one of the engine's own events.
    AuditAction {
        Start => "start",
        /// A start that joined the same work, already queued.
        StartJoined => "start_joined",
        PauseSchedule => "pause_schedule",
        PauseJob => "pause_job",
        PauseQueue => "pause_queue",
        PauseAll => "pause_all",
        ResumeSchedule => "resume_schedule",
        ResumeJob => "resume_job",
        ResumeQueue => "resume_queue",
        ResumeAll => "resume_all",
        AddOverride => "add_override",
        RemoveOverride => "remove_override",
        StartBackfill => "start_backfill",
        CancelBackfill => "cancel_backfill",
        CancelRun => "cancel_run",
        CancelChain => "cancel_chain",
        Retry => "retry",
        MarkSucceeded => "mark_succeeded",
        CheckNow => "check_now",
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
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("rate_limited")).unwrap(), ErrorCode::RateLimited);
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
        assert_eq!("command".parse(), Ok(JobKind::Command));
        assert!(!RunStatus::ALL.contains(&RunStatus::Unknown));
    }

    #[test]
    fn parsing_refuses_a_word_outside_the_set() {
        let refused = "faild".parse::<RunStatus>().unwrap_err();
        assert_eq!(refused.word, "faild");
        assert_eq!(
            refused.to_string(),
            "`faild` is not a RunStatus; expected one of `queued`, `running`, `succeeded`, `skipped`, `failed`, \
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
    fn a_word_from_a_newer_scheduler_reads_as_unknown() {
        assert_eq!(serde_json::from_value::<RunStatus>(json!("paused_forever")).unwrap(), RunStatus::Unknown);
        assert_eq!(serde_json::from_value::<SkippedBecause>(json!("a new reason")).unwrap(), SkippedBecause::Unknown);
        assert_eq!(serde_json::from_value::<ErrorCode>(json!("unknown")).unwrap(), ErrorCode::Unknown);
    }
}
