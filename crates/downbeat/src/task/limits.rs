//! Limits: how a run of a task executes, set on the task's pipeline entry from the defaults.

use std::ops::RangeInclusive;
use std::time::Duration;

use super::Queue;
use crate::units::format_duration;

/// Every limit a task can set, with the defaults from the design. A task starts from
/// [`Limits::DEFAULT`], and its pipeline entry's setters change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The lane the run waits in. A worker serves chosen queues.
    pub queue: Queue,
    /// Higher is picked first within a queue.
    pub priority: i16,
    /// The function is cancelled, then killed, after this long.
    pub timeout: Duration,
    /// How long the function or program has to stop once asked (a timeout, a cancel), before it
    /// is killed. `None` takes the definition's `Settings::time_to_stop`. A worker's shutdown never
    /// waits longer than the definition's, which `stop_within` bounds. A lost lease kills at once.
    pub time_to_stop: Option<Duration>,
    /// How many failed calls a run may have before it fails for good.
    pub attempts: u16,
    /// The delay before the next attempt.
    pub retry_after: Backoff,
    /// Which failures deserve another attempt.
    pub retry_on: FailureSet,
    /// How often a waiting run is looked at again.
    pub if_not_ready_wait: Duration,
    /// A run still waiting this long after it was created fails.
    pub start_within: Duration,
    /// What a run takes turns on: the same work, or with `one_at_a_time_per = field` that field's value.
    pub turn: Turn,
    /// How long finished runs stay in the history.
    pub keep_runs_for: Duration,
    /// Also keep only this many of the newest runs that did not fail.
    pub keep_chains_at_most: Option<u32>,
    /// Tell the product, once, when the task has not succeeded for this long.
    pub expect_success_every: Option<Duration>,
}

impl Limits {
    /// The defaults every task starts from.
    pub(crate) const DEFAULT: Limits = Limits {
        queue: Queue::DEFAULT,
        priority: 0,
        timeout: Duration::from_mins(5),
        time_to_stop: None,
        attempts: 1,
        retry_after: Backoff { first: Duration::from_secs(30), max: Duration::from_mins(10) },
        retry_on: FailureSet::ERROR,
        if_not_ready_wait: Duration::from_mins(1),
        start_within: Duration::from_hours(24),
        turn: Turn::SameWork,
        keep_runs_for: Duration::from_hours(30 * 24),
        keep_chains_at_most: None,
        expect_success_every: None,
    };

    /// The delay before attempt `next_attempt` (2 for the first retry): doubling from the first
    /// delay up to the cap.
    fn wait_before_attempt(&self, next_attempt: u32) -> Duration {
        let doublings = next_attempt.saturating_sub(2).min(30);
        self.retry_after.first.saturating_mul(1 << doublings).min(self.retry_after.max)
    }

    /// Whether a failure of this kind on attempt number `attempt` (counting from 1) gets another.
    pub(crate) fn retries(&self, kind: Failure, attempt: u16) -> bool {
        self.retry_on.contains(kind) && attempt < self.attempts
    }

    /// The wait before the next attempt after a failure of this kind on attempt number `attempt`,
    /// or `None` when the run fails for good.
    pub(crate) fn wait_before_retry(&self, kind: Failure, attempt: u32) -> Option<Duration> {
        self.retries(kind, u16::try_from(attempt).unwrap_or(u16::MAX)).then(|| self.wait_before_attempt(attempt + 1))
    }

    /// Why these limits cannot work as written, for `check`.
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.attempts == 0 {
            problems.push("attempts must be 1 or more; a run's first call is its first attempt".to_owned());
        }
        // Only a second attempt waits retry_after or reads `retry_on`, so with one they do nothing.
        if self.attempts <= 1 {
            if self.retry_on != Limits::DEFAULT.retry_on {
                problems.push("retry_on has no effect with one attempt; set attempts to 2 or more".to_owned());
            }
            if self.retry_after != Limits::DEFAULT.retry_after {
                problems.push("retry_after has no effect with one attempt; set attempts to 2 or more".to_owned());
            }
        }
        if self.retry_after.first > self.retry_after.max {
            problems.push(format!(
                "retry_after starts at {}, above its maximum of {}; write it first..=max",
                format_duration(self.retry_after.first),
                format_duration(self.retry_after.max)
            ));
        }
        // A zero timeout ends every call at once, a zero if_not_ready_wait requeues a waiting run without a
        // pause, a zero start_within fails every queued run at once, a zero time_to_stop kills a call as
        // soon as it is asked to stop, a zero keep prunes every run as it ends, and a zero expected
        // success reports the task overdue all the time.
        let zero = [
            ("timeout", Some(self.timeout)),
            ("if_not_ready_wait", Some(self.if_not_ready_wait)),
            ("start_within", Some(self.start_within)),
            ("time_to_stop", self.time_to_stop),
            ("keep_runs_for", Some(self.keep_runs_for)),
            ("expect_success_every", self.expect_success_every),
        ]
        .into_iter()
        .filter(|(_, duration)| duration.is_some_and(|duration| duration.is_zero()))
        .map(|(name, _)| format!("{name} must be more than zero"));
        problems.extend(zero);
        if self.keep_chains_at_most == Some(0) {
            problems.push(
                "keep_chains_at_most must be 1 or more; leave it out to keep runs for keep_runs_for alone".to_owned(),
            );
        }
        problems
    }

    /// The longest a run can work, in words: every try up to its timeout, and the waits between
    /// tries. Time spent waiting in the queue, for a turn or until ready, the time to stop and a
    /// shutdown's requeue, which spends no try, are not counted.
    pub(crate) fn longest_run(&self) -> String {
        let each = format!("each try up to {}", format_duration(self.timeout));
        let waits: Vec<Duration> =
            (2..=u32::from(self.attempts)).map(|attempt| self.wait_before_attempt(attempt)).collect();
        let total = self.timeout.saturating_mul(u32::from(self.attempts)) + waits.iter().sum::<Duration>();
        let total = format!("at most {} of work", format_duration(total));
        let (Some(shortest), Some(longest)) = (waits.first(), waits.last()) else {
            return format!("{each}; no retry; {total}");
        };
        let apart = if shortest == longest {
            format_duration(*shortest)
        } else {
            format!("{} to {}", format_duration(*shortest), format_duration(*longest))
        };
        let on = self.retry_on.describe();
        format!("{each}; up to {} tries on {on}, {apart} apart; {total}", self.attempts)
    }

    /// The limits that differ from the defaults, in words, for `check` and the API.
    pub(crate) fn describe(&self) -> Vec<String> {
        let default = &Limits::DEFAULT;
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
        if let Some(grace) = self.time_to_stop {
            lines.push(format!("time to stop {}", format_duration(grace)));
        }
        if self.attempts != default.attempts || self.retry_after != default.retry_after {
            lines.push(format!(
                "attempts {}, retry after {}..={}",
                self.attempts,
                format_duration(self.retry_after.first),
                format_duration(self.retry_after.max)
            ));
        }
        if self.retry_on != default.retry_on {
            lines.push(format!("retry on {}", self.retry_on.describe()));
        }
        if self.if_not_ready_wait != default.if_not_ready_wait {
            lines.push(format!("if not ready wait {}", format_duration(self.if_not_ready_wait)));
        }
        if self.start_within != default.start_within {
            lines.push(format!("start within {}", format_duration(self.start_within)));
        }
        lines.extend(self.turn.describe());
        if self.keep_runs_for != default.keep_runs_for {
            lines.push(format!("keep runs for {}", format_duration(self.keep_runs_for)));
        }
        if let Some(count) = self.keep_chains_at_most {
            lines.push(format!("keep at most {count} chains"));
        }
        if let Some(every) = self.expect_success_every {
            lines.push(format!("expect success every {}", format_duration(every)));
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
pub enum Failure {
    /// The function returned an error (or a program task's program exited with a failure status).
    Error,
    /// The function ran past its timeout.
    Timeout,
    /// The child process crashed.
    Crash,
}

/// A set of [`Failure`] kinds, written `.retry_on([Failure::Error, Failure::Timeout])`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FailureSet(u8);

impl FailureSet {
    /// Retry on [`Failure::Error`] only: the default.
    pub(crate) const ERROR: FailureSet = FailureSet::of(&[Failure::Error]);

    /// The set of these kinds.
    pub(crate) const fn of(kinds: &[Failure]) -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < kinds.len() {
            bits |= 1 << kinds[index] as u8;
            index += 1;
        }
        FailureSet(bits)
    }

    /// Whether a failure of this kind is retried.
    pub(crate) const fn contains(self, kind: Failure) -> bool {
        self.0 & (1 << kind as u8) != 0
    }

    fn describe(self) -> String {
        [Failure::Error, Failure::Timeout, Failure::Crash]
            .into_iter()
            .filter(|kind| self.contains(*kind))
            .map(|kind| match kind {
                Failure::Error => "error",
                Failure::Timeout => "timeout",
                Failure::Crash => "crash",
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What a run takes turns on, so two runs never execute at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    /// The default: runs for the same work (same input) take turns.
    SameWork,
    /// `one_at_a_time_per = field`: no two runs with the same value of that input field execute at once.
    OneAtATimePer(OneAtATimePerField),
}

/// The input field `one_at_a_time_per` names, as the input's JSON spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OneAtATimePerField(pub(crate) &'static str);

impl Turn {
    /// The turn in words, or `None` for the default.
    pub(crate) fn describe(self) -> Option<String> {
        match self {
            Turn::SameWork => None,
            Turn::OneAtATimePer(field) => Some(format!("one at a time per {}", field.0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::DurationExt;

    #[test]
    fn retry_after_doubles_up_to_its_cap() {
        let limits = Limits { retry_after: (30.seconds()..=2.minutes()).into(), ..Limits::DEFAULT };
        assert_eq!(limits.wait_before_attempt(2), 30.seconds());
        assert_eq!(limits.wait_before_attempt(3), 60.seconds());
        assert_eq!(limits.wait_before_attempt(4), 2.minutes());
        assert_eq!(limits.wait_before_attempt(9), 2.minutes());
    }

    #[test]
    fn retries_only_listed_kinds_while_attempts_remain() {
        let limits =
            Limits { attempts: 3, retry_on: FailureSet::of(&[Failure::Error, Failure::Timeout]), ..Limits::DEFAULT };
        assert!(limits.retries(Failure::Timeout, 1));
        assert!(!limits.retries(Failure::Crash, 1));
        assert!(!limits.retries(Failure::Error, 3));
    }

    #[test]
    fn the_longest_run_counts_every_try_and_the_waits_between() {
        assert_eq!(Limits::DEFAULT.longest_run(), "each try up to 5m; no retry; at most 5m of work");
        let twice = Limits { attempts: 2, timeout: 75.minutes(), ..Limits::DEFAULT };
        assert_eq!(
            twice.longest_run(),
            "each try up to 1h15m; up to 2 tries on error, 30s apart; at most 2h30m30s of work"
        );
        let three = Limits {
            attempts: 3,
            timeout: 2.hours(),
            retry_after: (1.minutes()..=20.minutes()).into(),
            retry_on: FailureSet::of(&[Failure::Error, Failure::Timeout]),
            ..Limits::DEFAULT
        };
        assert_eq!(
            three.longest_run(),
            "each try up to 2h; up to 3 tries on error, timeout, 1m to 2m apart; at most 6h3m of work"
        );
    }

    #[test]
    fn describes_only_what_differs() {
        assert!(Limits::DEFAULT.describe().is_empty());
        let heavy = Limits { queue: super::Queue::named("heavy"), timeout: Duration::from_hours(2), ..Limits::DEFAULT };
        assert_eq!(heavy.describe(), vec!["queue heavy", "timeout 2h"]);
    }
}
