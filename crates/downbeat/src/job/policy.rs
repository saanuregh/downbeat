//! Policies: how a run of a job executes. Written in `#[job(…)]` or `#[program(…)]`, on top of a
//! preset (a product's own `Policy` constant) when one is named.

use std::ops::RangeInclusive;
use std::time::Duration;

use crate::units::{Bytes, format_duration};

/// Every policy a job can set, with the defaults from the design.
///
/// `#[job(…)]` builds one of these from its arguments, starting from a preset when one is named:
/// a product's own constant of this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The lane the run waits in. A worker serves chosen queues.
    pub queue: &'static str,
    /// Higher is picked first within a queue.
    pub priority: i16,
    /// The function is cancelled, then killed, after this long.
    pub timeout: Duration,
    /// How long the function or program has to stop once asked (a timeout, a cancel, a lost
    /// lease), before it is killed. `None` takes the definition's `Settings::kill_grace`. A
    /// worker's shutdown never waits longer than the definition's, which `stop_within` bounds.
    pub kill_grace: Option<Duration>,
    /// How many failed calls a run may have before it fails for good.
    pub attempts: u16,
    /// The delay before the next attempt.
    pub backoff: Backoff,
    /// Which failures deserve another attempt.
    pub retry_on: RetryOnSet,
    /// How often a waiting run is looked at again.
    pub recheck_every: Duration,
    /// A run still waiting this long after it was created fails.
    pub give_up_after: Duration,
    /// What a run takes turns on, beyond "the same work". A preset can leave it or choose
    /// `Turn::OneAtATime`; only `one_per = field` builds a [`Turn::OnePer`].
    pub turn: Turn,
    /// The run is killed above this resident memory.
    pub max_memory: Option<Bytes>,
    /// How long finished runs stay in the history.
    pub keep_runs_for: Duration,
    /// Also keep only this many of the newest runs that did not fail.
    pub keep_runs_at_most: Option<u32>,
    /// Tell the product, once, when the job has not succeeded for this long.
    pub expect_success_every: Option<Duration>,
    /// The job honours `run.is_dry_run()`; only such a job accepts a dry run.
    pub supports_dry_run: bool,
}

impl Policy {
    /// The defaults every job starts from.
    pub const DEFAULT: Policy = Policy {
        queue: "default",
        priority: 0,
        timeout: Duration::from_mins(5),
        kill_grace: None,
        attempts: 1,
        backoff: Backoff { first: Duration::from_secs(30), max: Duration::from_mins(10) },
        retry_on: RetryOnSet::ERROR,
        recheck_every: Duration::from_mins(1),
        give_up_after: Duration::from_hours(24),
        turn: Turn::SameWork,
        max_memory: None,
        keep_runs_for: Duration::from_hours(30 * 24),
        keep_runs_at_most: None,
        expect_success_every: None,
        supports_dry_run: false,
    };

    /// The delay before attempt `next_attempt` (2 for the first retry): doubling from the first
    /// delay up to the cap.
    fn backoff_before(&self, next_attempt: u32) -> Duration {
        let doublings = next_attempt.saturating_sub(2).min(30);
        self.backoff.first.saturating_mul(1 << doublings).min(self.backoff.max)
    }

    /// Whether a failure of this kind on attempt number `attempt` (counting from 1) gets another.
    pub(crate) fn retries(&self, kind: RetryOn, attempt: u16) -> bool {
        self.retry_on.contains(kind) && attempt < self.attempts
    }

    /// The wait before the next attempt after a failure of this kind on attempt number `attempt`,
    /// or `None` when the run fails for good.
    pub(crate) fn retry_after(&self, kind: RetryOn, attempt: u32) -> Option<Duration> {
        self.retries(kind, u16::try_from(attempt).unwrap_or(u16::MAX)).then(|| self.backoff_before(attempt + 1))
    }

    /// Why these policies cannot work as written, for `check`.
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.attempts == 0 {
            problems.push("attempts must be 1 or more; a run's first call is its first attempt".to_owned());
        }
        // Only a second attempt waits a backoff or reads `retry_on`, so with one they do nothing.
        if self.attempts <= 1 {
            if self.retry_on != Policy::DEFAULT.retry_on {
                problems.push("retry_on has no effect with one attempt; set attempts to 2 or more".to_owned());
            }
            if self.backoff != Policy::DEFAULT.backoff {
                problems.push("backoff has no effect with one attempt; set attempts to 2 or more".to_owned());
            }
        }
        if self.backoff.first > self.backoff.max {
            problems.push(format!(
                "backoff starts at {}, above its maximum of {}; write it first..=max",
                format_duration(self.backoff.first),
                format_duration(self.backoff.max)
            ));
        }
        // A zero timeout ends every call at once, a zero recheck requeues a waiting run without a
        // pause, and a zero give-up fails every queued run at once.
        let zero =
            [("timeout", self.timeout), ("recheck_every", self.recheck_every), ("give_up_after", self.give_up_after)]
                .into_iter()
                .filter(|(_, duration)| duration.is_zero())
                .map(|(name, _)| format!("{name} must be more than zero"));
        problems.extend(zero);
        if self.keep_runs_at_most == Some(0) {
            problems.push(
                "keep_runs_at_most must be 1 or more; leave it out to keep runs for keep_runs_for alone".to_owned(),
            );
        }
        problems
    }

    /// The policies that differ from the defaults, in words, for `check` and the API.
    pub(crate) fn describe(&self) -> Vec<String> {
        let default = &Policy::DEFAULT;
        let mut lines = Vec::new();
        if self.queue != default.queue {
            lines.push(format!("queue {}", self.queue));
        }
        if self.priority != default.priority {
            lines.push(format!("priority {}", self.priority));
        }
        if self.timeout != default.timeout {
            lines.push(format!("timeout {}", format_duration(self.timeout)));
        }
        if let Some(grace) = self.kill_grace {
            lines.push(format!("kill grace {}", format_duration(grace)));
        }
        if self.attempts != default.attempts || self.backoff != default.backoff {
            lines.push(format!(
                "attempts {}, backoff {}..={}",
                self.attempts,
                format_duration(self.backoff.first),
                format_duration(self.backoff.max)
            ));
        }
        if self.retry_on != default.retry_on {
            lines.push(format!("retry on {}", self.retry_on.describe()));
        }
        if self.recheck_every != default.recheck_every {
            lines.push(format!("recheck every {}", format_duration(self.recheck_every)));
        }
        if self.give_up_after != default.give_up_after {
            lines.push(format!("give up after {}", format_duration(self.give_up_after)));
        }
        lines.extend(self.turn.describe());
        if let Some(Bytes(bytes)) = self.max_memory {
            lines.push(format!("max memory {} MiB", bytes >> 20));
        }
        if self.keep_runs_for != default.keep_runs_for {
            lines.push(format!("keep runs for {}", format_duration(self.keep_runs_for)));
        }
        if let Some(count) = self.keep_runs_at_most {
            lines.push(format!("keep at most {count} runs"));
        }
        if let Some(every) = self.expect_success_every {
            lines.push(format!("expect success every {}", format_duration(every)));
        }
        if self.supports_dry_run {
            lines.push("supports dry run".to_owned());
        }
        lines
    }
}

/// The delay before another attempt: doubling from `first` up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The delay before the first retry.
    pub first: Duration,
    /// The longest delay, which doubling never exceeds.
    pub max: Duration,
}

impl From<Duration> for Backoff {
    /// A single duration is a constant delay.
    fn from(delay: Duration) -> Self {
        Backoff { first: delay, max: delay }
    }
}

impl From<RangeInclusive<Duration>> for Backoff {
    fn from(range: RangeInclusive<Duration>) -> Self {
        Backoff { first: *range.start(), max: *range.end() }
    }
}

/// A kind of failure that may deserve another attempt. A panic never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryOn {
    /// The function returned an error (or a program job's program exited with a failure status).
    Error,
    /// The function ran past its timeout.
    Timeout,
    /// The child process crashed.
    Crash,
    /// The child process went over its memory limit.
    OutOfMemory,
}

/// A set of [`RetryOn`] kinds, written `retry_on = [Error, Timeout]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryOnSet(u8);

impl RetryOnSet {
    /// Retry on [`RetryOn::Error`] only: the default.
    pub const ERROR: RetryOnSet = RetryOnSet::of(&[RetryOn::Error]);

    /// The set of these kinds.
    pub const fn of(kinds: &[RetryOn]) -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < kinds.len() {
            bits |= 1 << kinds[index] as u8;
            index += 1;
        }
        RetryOnSet(bits)
    }

    /// Whether a failure of this kind is retried.
    pub const fn contains(self, kind: RetryOn) -> bool {
        self.0 & (1 << kind as u8) != 0
    }

    fn describe(self) -> String {
        [RetryOn::Error, RetryOn::Timeout, RetryOn::Crash, RetryOn::OutOfMemory]
            .into_iter()
            .filter(|kind| self.contains(*kind))
            .map(|kind| match kind {
                RetryOn::Error => "error",
                RetryOn::Timeout => "timeout",
                RetryOn::Crash => "crash",
                RetryOn::OutOfMemory => "out of memory",
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What a run takes turns on, so two runs never execute at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The default: runs for the same work (same input) take turns.
    SameWork,
    /// `one_at_a_time`: no two runs of the job execute at once.
    OneAtATime,
    /// `one_per = field`: no two runs with the same value of that input field execute at once.
    OnePer(OnePerField),
}

/// The input field `one_per` names. Only `#[job(one_per = field)]` builds one, because a turn on a
/// field needs the function that reads the field's value, which the macro generates beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnePerField(pub(crate) &'static str);

impl Turn {
    /// The turn in words, or `None` for the default.
    pub(crate) fn describe(self) -> Option<String> {
        match self {
            Turn::SameWork => None,
            Turn::OneAtATime => Some("one at a time".to_owned()),
            Turn::OnePer(field) => Some(format!("one per {}", field.0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::DurationExt;

    #[test]
    fn backoff_doubles_up_to_its_cap() {
        let policy = Policy { backoff: (30.seconds()..=2.minutes()).into(), ..Policy::DEFAULT };
        assert_eq!(policy.backoff_before(2), 30.seconds());
        assert_eq!(policy.backoff_before(3), 60.seconds());
        assert_eq!(policy.backoff_before(4), 2.minutes());
        assert_eq!(policy.backoff_before(9), 2.minutes());
    }

    #[test]
    fn retries_only_listed_kinds_while_attempts_remain() {
        let policy =
            Policy { attempts: 3, retry_on: RetryOnSet::of(&[RetryOn::Error, RetryOn::Timeout]), ..Policy::DEFAULT };
        assert!(policy.retries(RetryOn::Timeout, 1));
        assert!(!policy.retries(RetryOn::Crash, 1));
        assert!(!policy.retries(RetryOn::Error, 3));
    }

    #[test]
    fn describes_only_what_differs() {
        assert!(Policy::DEFAULT.describe().is_empty());
        let heavy = Policy { queue: "heavy", timeout: Duration::from_hours(2), ..Policy::DEFAULT };
        assert_eq!(heavy.describe(), vec!["queue heavy", "timeout 2h"]);
    }
}
