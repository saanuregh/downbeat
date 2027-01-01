//! Limits: how a run of a task executes, set on the task's pipeline entry from the defaults.

use std::ops::RangeInclusive;
use std::time::Duration;

use super::Queue;
use crate::units::format_duration;

/// Every limit a task can set, with its default. A task starts from the defaults, and its pipeline
/// entry's setters change it. A test reads each through the getter named as its setter, from
/// [`CheckedTask::limits`](crate::testing::CheckedTask::limits).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// The lane the run waits in. A worker serves chosen queues.
    pub(crate) queue: Queue,
    /// Higher is picked first within a queue.
    pub(crate) priority: i16,
    /// The function is cancelled, then killed, after this long.
    pub(crate) timeout: Duration,
    /// How long the function and the programs it runs have to stop once asked (a timeout, a
    /// cancel), before they are killed. `None` takes the definition's `Settings::time_to_stop`. A
    /// worker's shutdown never waits longer than the definition's, which `shutdown_within` bounds. A
    /// lost lease kills at once.
    pub(crate) time_to_stop: Option<Duration>,
    /// How many more attempts a run gets after a failed one, before it fails for good.
    pub(crate) retries: u16,
    /// The delay before a retry; `None` until the entry sets it, so `check` can tell a setting
    /// from the default. Read it through `Limits::retry_after`.
    pub(crate) retry_after: Option<Backoff>,
    /// Which failures deserve a retry; `None` until the entry sets it, as for `retry_after`. Read
    /// it through `Limits::retry_on_kinds`.
    pub(crate) retry_on: Option<FailureSet>,
    /// How long a run whose function said `not_ready` waits before it is called again, unless it is
    /// parked for the next scheduled time.
    pub(crate) if_not_ready_wait: Duration,
    /// A not-ready run that a scheduled time of the task can join waits for the next one instead
    /// (`conditions::waits_for_next_scheduled_time`).
    pub(crate) if_not_ready_wait_for_next_scheduled_time: bool,
    /// A run not started this long after it was due, or after it was created when that is later,
    /// ends `expired`.
    pub(crate) start_within: Duration,
    /// A run that ends `expired` needs no attention.
    pub(crate) expire_quietly: bool,
    /// What a run takes turns on: the same work, or with `one_at_a_time_per = field` that field's value.
    pub(crate) turn: Turn,
    /// How long finished runs stay in the history.
    pub(crate) keep_runs_for: Duration,
    /// Also keep only this many of the newest chains the task started whose first run did not fail.
    pub(crate) keep_chains_at_most: Option<u32>,
    /// Tell the product, once, when the task has not succeeded for this long.
    pub(crate) expect_success_every: Option<Duration>,
}

impl Limits {
    /// The defaults every task starts from.
    pub(crate) const DEFAULT: Limits = Limits {
        queue: Queue::DEFAULT,
        priority: 0,
        timeout: Duration::from_mins(5),
        time_to_stop: None,
        retries: 0,
        retry_after: None,
        retry_on: None,
        if_not_ready_wait: Duration::from_mins(1),
        if_not_ready_wait_for_next_scheduled_time: false,
        start_within: Duration::from_hours(24),
        expire_quietly: false,
        turn: Turn::SameWork,
        keep_runs_for: Duration::from_hours(30 * 24),
        keep_chains_at_most: None,
        expect_success_every: None,
    };

    /// The lane the run waits in.
    pub fn queue(&self) -> Queue {
        self.queue
    }

    /// Higher is picked first within a queue.
    pub fn priority(&self) -> i16 {
        self.priority
    }

    /// The function is cancelled, then killed, after this long.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The timeout; `None` for `Duration::MAX`, which asks for none.
    pub(crate) fn time_limit(&self) -> Option<Duration> {
        (self.timeout != Duration::MAX).then_some(self.timeout)
    }

    /// How many more attempts a run gets after a failed one.
    pub fn retries(&self) -> u16 {
        self.retries
    }

    /// Which failures are retried, the entry's or the default: every kind.
    pub fn retry_on(&self) -> Vec<Failure> {
        let kinds = self.retry_on_kinds();
        [Failure::Error, Failure::Timeout, Failure::Crash].into_iter().filter(|kind| kinds.contains(*kind)).collect()
    }

    /// How long a not-ready run waits before it is called again, unless it is parked for the next
    /// scheduled time.
    pub fn if_not_ready_wait(&self) -> Duration {
        self.if_not_ready_wait
    }

    /// Whether a not-ready run that a scheduled time of the task can join waits for the next one.
    pub fn if_not_ready_wait_for_next_scheduled_time(&self) -> bool {
        self.if_not_ready_wait_for_next_scheduled_time
    }

    /// A run not started this long after it was due ends `expired`.
    pub fn start_within(&self) -> Duration {
        self.start_within
    }

    /// Whether a run that ends `expired` needs no attention.
    pub fn expire_quietly(&self) -> bool {
        self.expire_quietly
    }

    /// The input field runs take turns on, or `None` when runs for the same work take turns.
    pub fn one_at_a_time_per(&self) -> Option<&'static str> {
        match self.turn {
            Turn::SameWork => None,
            Turn::OneAtATimePer(field) => Some(field.0),
        }
    }

    /// How long finished runs stay in the history.
    pub fn keep_runs_for(&self) -> Duration {
        self.keep_runs_for
    }

    /// How many of the newest chains the task started are kept, when the entry limits them.
    pub fn keep_chains_at_most(&self) -> Option<u32> {
        self.keep_chains_at_most
    }

    /// How long the task may go without a success before the product is told.
    pub fn expect_success_every(&self) -> Option<Duration> {
        self.expect_success_every
    }

    /// The delay before a retry when the entry sets none: 30 seconds doubling up to 10 minutes.
    const DEFAULT_RETRY_AFTER: Backoff = Backoff { first: Duration::from_secs(30), max: Duration::from_mins(10) };

    /// The delay before a retry, the entry's or the default.
    pub fn retry_after(&self) -> Backoff {
        self.retry_after.unwrap_or(Limits::DEFAULT_RETRY_AFTER)
    }

    /// Which failures are retried, the entry's or the default: every kind.
    pub(crate) fn retry_on_kinds(&self) -> FailureSet {
        self.retry_on.unwrap_or(FailureSet::ALL)
    }

    /// How many tries a run gets in all: the first and its retries. The reasons and the API count
    /// in tries.
    pub(crate) fn tries(&self) -> u32 {
        u32::from(self.retries) + 1
    }

    /// The delay before retry number `retry` (1 for the first): doubling from the first delay up
    /// to the cap.
    fn wait_before(&self, retry: u32) -> Duration {
        let retry_after = self.retry_after();
        let doublings = retry.saturating_sub(1).min(30);
        retry_after.first.saturating_mul(1 << doublings).min(retry_after.max)
    }

    /// Whether a failure of this kind, after `retries_done` retries, gets another try.
    fn retries_after(&self, kind: Failure, retries_done: u32) -> bool {
        self.retry_on_kinds().contains(kind) && retries_done < u32::from(self.retries)
    }

    /// The wait before the next try after a failure of this kind, after `retries_done` retries,
    /// or `None` when the run fails for good.
    pub(crate) fn wait_before_retry(&self, kind: Failure, retries_done: u32) -> Option<Duration> {
        self.retries_after(kind, retries_done).then(|| self.wait_before(retries_done + 1))
    }

    /// Why these limits cannot work as written, for `check`.
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        // Only a retry waits retry_after or reads retry_on, so without retries they do nothing,
        // even when set to the default.
        if self.retries == 0 {
            if self.retry_on.is_some() {
                problems.push("retry_on has no effect without retries; set retries to 1 or more".to_owned());
            }
            if self.retry_after.is_some() {
                problems.push("retry_after has no effect without retries; set retries to 1 or more".to_owned());
            }
        }
        let retry_after = self.retry_after();
        if retry_after.first > retry_after.max {
            problems.push(format!(
                "retry_after starts at {}, above its maximum of {}; write it first..=max",
                format_duration(retry_after.first),
                format_duration(retry_after.max)
            ));
        }
        // A zero timeout ends every call at once, a zero if_not_ready_wait requeues a waiting run without a
        // pause, a zero start_within expires every queued run at once, a zero time_to_stop kills a call as
        // soon as it is asked to stop, a zero keep prunes every run as it ends, and a zero expected
        // success reports the task overdue all the time.
        let zero = [
            ("timeout", Some(self.timeout)),
            ("if_not_ready_wait", Some(self.if_not_ready_wait())),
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
        let (each, total) = match self.time_limit().zip(self.most_work()) {
            Some((timeout, total)) => {
                let each = format!("each try up to {}", format_duration(timeout));
                (each, format!("at most {} of work", format_duration(total)))
            }
            None => ("no timeout".to_owned(), "no limit on its work".to_owned()),
        };
        let Some(apart) = self.tries_apart() else {
            return format!("{each}; no retry; {total}");
        };
        let on = self.retry_on_kinds().describe();
        format!("{each}; up to {} tries on {on}, {apart} apart; {total}", self.tries())
    }

    /// The longest a run can work: every try up to its timeout, and the waits between them. `None` without a timeout.
    pub(crate) fn most_work(&self) -> Option<Duration> {
        let worked = self.time_limit()?.saturating_mul(self.tries());
        let waits = (1..=u32::from(self.retries)).map(|retry| self.wait_before(retry));
        Some(waits.fold(worked, Duration::saturating_add))
    }

    /// How long a run waits between its tries: "30s", or "1m to 10m" when the waits grow. `None` for a single try.
    pub(crate) fn tries_apart(&self) -> Option<String> {
        if self.retries == 0 {
            return None;
        }
        let (shortest, longest) = (self.wait_before(1), self.wait_before(u32::from(self.retries)));
        Some(if shortest == longest {
            format_duration(shortest)
        } else {
            format!("{} to {}", format_duration(shortest), format_duration(longest))
        })
    }

    /// The limits that differ from the defaults, in words, for `check` and the API.
    pub(crate) fn describe(&self) -> Vec<String> {
        // No `..`: a new field does not compile until `check` prints it.
        let Limits {
            queue: _,
            priority: _,
            timeout: _,
            time_to_stop: _,
            retries: _,
            retry_after: _,
            retry_on: _,
            if_not_ready_wait: _,
            if_not_ready_wait_for_next_scheduled_time: _,
            start_within: _,
            expire_quietly: _,
            turn: _,
            keep_runs_for: _,
            keep_chains_at_most: _,
            expect_success_every: _,
        } = self;
        let default = &Limits::DEFAULT;
        let mut lines = Vec::new();
        if self.queue != default.queue {
            lines.push(format!("queue {}", self.queue));
        }
        if self.priority != default.priority {
            lines.push(format!("priority {}", self.priority));
        }
        if self.timeout != default.timeout {
            lines.push(
                self.time_limit()
                    .map_or("no timeout".to_owned(), |timeout| format!("timeout {}", format_duration(timeout))),
            );
        }
        if let Some(grace) = self.time_to_stop {
            lines.push(format!("time to stop {}", format_duration(grace)));
        }
        if self.retries != default.retries || self.retry_after() != default.retry_after() {
            let retry_after = self.retry_after();
            lines.push(format!(
                "retries {}, retry after {}..={}",
                self.retries,
                format_duration(retry_after.first),
                format_duration(retry_after.max)
            ));
        }
        if self.retry_on_kinds() != default.retry_on_kinds() {
            lines.push(format!("retry on {}", self.retry_on_kinds().describe()));
        }
        let wait = format_duration(self.if_not_ready_wait);
        if self.if_not_ready_wait_for_next_scheduled_time {
            lines.push(format!("if not ready wait for the next scheduled time, otherwise {wait}"));
        } else if self.if_not_ready_wait != default.if_not_ready_wait {
            lines.push(format!("if not ready wait {wait}"));
        }
        if self.start_within != default.start_within {
            lines.push(format!("start within {}", format_duration(self.start_within)));
        }
        if self.expire_quietly {
            lines.push("expires quietly".to_owned());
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

/// The delay before a retry: doubling from `first` up to `max`.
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

/// A kind of failure that may deserve a retry. A panic never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Failure {
    /// The function returned an error, or a program it ran exited with a failure status.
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
    /// Retry on every kind: the default.
    pub(crate) const ALL: FailureSet = FailureSet::of(&[Failure::Error, Failure::Timeout, Failure::Crash]);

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
        let limits = Limits { retry_after: Some((30.seconds()..=2.minutes()).into()), ..Limits::DEFAULT };
        assert_eq!(limits.wait_before(1), 30.seconds());
        assert_eq!(limits.wait_before(2), 60.seconds());
        assert_eq!(limits.wait_before(3), 2.minutes());
        assert_eq!(limits.wait_before(8), 2.minutes());
    }

    #[test]
    fn retries_only_listed_kinds_while_retries_remain() {
        let limits = Limits {
            retries: 2,
            retry_on: Some(FailureSet::of(&[Failure::Error, Failure::Timeout])),
            ..Limits::DEFAULT
        };
        assert!(limits.retries_after(Failure::Timeout, 0));
        assert!(!limits.retries_after(Failure::Crash, 0));
        assert!(limits.retries_after(Failure::Error, 1));
        assert!(!limits.retries_after(Failure::Error, 2));
    }

    #[test]
    fn retries_every_kind_by_default() {
        let limits = Limits { retries: 1, ..Limits::DEFAULT };
        for kind in [Failure::Error, Failure::Timeout, Failure::Crash] {
            assert!(limits.retries_after(kind, 0), "{kind:?}");
        }
        assert!(!Limits::DEFAULT.retries_after(Failure::Error, 0));
    }

    #[test]
    fn the_longest_run_counts_every_try_and_the_waits_between() {
        assert_eq!(Limits::DEFAULT.longest_run(), "each try up to 5m; no retry; at most 5m of work");
        let twice = Limits { retries: 1, timeout: 75.minutes(), ..Limits::DEFAULT };
        assert_eq!(
            twice.longest_run(),
            "each try up to 1h15m; up to 2 tries on error, timeout, crash, 30s apart; at most 2h30m30s of work"
        );
        let three = Limits {
            retries: 2,
            timeout: 2.hours(),
            retry_after: Some((1.minutes()..=20.minutes()).into()),
            retry_on: Some(FailureSet::of(&[Failure::Error, Failure::Timeout])),
            ..Limits::DEFAULT
        };
        assert_eq!(
            three.longest_run(),
            "each try up to 2h; up to 3 tries on error, timeout, 1m to 2m apart; at most 6h3m of work"
        );
    }

    #[test]
    fn a_timeout_without_end_is_no_timeout() {
        let endless = Limits { retries: 1, timeout: Duration::MAX, ..Limits::DEFAULT };
        assert_eq!(
            endless.longest_run(),
            "no timeout; up to 2 tries on error, timeout, crash, 30s apart; no limit on its work"
        );
        assert!(endless.describe().contains(&"no timeout".to_owned()), "{:?}", endless.describe());
        let nearly = Limits { timeout: Duration::MAX.saturating_sub(Duration::from_secs(1)), ..endless };
        assert!(nearly.longest_run().ends_with(&format!("at most {} of work", format_duration(Duration::MAX))));
    }

    #[test]
    fn describes_only_what_differs() {
        assert!(Limits::DEFAULT.describe().is_empty());
        let heavy = Limits { queue: super::Queue::named("heavy"), timeout: Duration::from_hours(2), ..Limits::DEFAULT };
        assert_eq!(heavy.describe(), vec!["queue heavy", "timeout 2h"]);
        let quiet = Limits { start_within: Duration::from_hours(6), expire_quietly: true, ..Limits::DEFAULT };
        assert_eq!(quiet.describe(), vec!["start within 6h", "expires quietly"]);
    }
}
