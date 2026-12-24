//! Deciding what firing each due schedule comes to ([`firing::fire`]), apart from the server's
//! loops. It calls the product's rules, which cannot be stopped once called, so each schedule is
//! decided on a thread of its own and the firing waits only so long for all of them. A schedule whose
//! rules take longer is reported as one that could not fire, and its answer is looked for every few
//! seconds and used when it comes, so a rule that is always slow makes its schedule late, not
//! stopped. Until then no other thread is started for it, so a rule that never answers holds one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::registry::Registry;
use crate::schedule::firing::{self, Fired, RETRY_FAILED_AFTER};
use crate::schedule::plan::ScheduleOverride;

/// How long a firing waits for the rules of the schedules it locked, all together: well inside the
/// 60 s Postgres lets a transaction sit idle.
const DECIDE_WITHIN: Duration = Duration::from_secs(5);

/// How soon a schedule's late answer is looked for again: soon enough that the run it makes is still
/// inside a short window, such as the minute of an `every(1.minutes())` schedule.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// What a schedule's firing is decided from, beside the time.
#[derive(Debug, Clone)]
pub(crate) struct Question {
    pub(crate) watermark: Timestamp,
    pub(crate) paused: bool,
    pub(crate) overrides: Vec<ScheduleOverride>,
}

impl Question {
    /// Whether an answer to this question answers `other` too. A paused schedule catches up on nothing, so
    /// its watermark, which moves while it waits, changes no answer.
    fn is_answered_as(&self, other: &Question) -> bool {
        self.paused == other.paused
            && self.overrides == other.overrides
            && (self.paused || self.watermark == other.watermark)
    }
}

/// A schedule whose rules are being asked.
#[derive(Debug)]
struct Asked {
    question: Question,
    since: Instant,
    /// When its rules were last reported as not answering.
    reported_at: Option<Timestamp>,
    answer: JoinHandle<Fired>,
}

impl Asked {
    fn ask(registry: &Arc<Registry>, name: &str, question: Question, now: Timestamp) -> Asked {
        let (registry, name, about) = (Arc::clone(registry), name.to_owned(), question.clone());
        let answer = tokio::task::spawn_blocking(move || {
            let Question { watermark, paused, overrides } = about;
            match registry.schedules.get(&name) {
                Some(schedule) => firing::fire(&registry, schedule, &overrides, paused, watermark, now),
                None => Fired::could_not_fire(watermark, now, format!("this build has no schedule named {name}")),
            }
        });
        Asked { question, since: Instant::now(), reported_at: None, answer }
    }

    /// What firing the schedule comes to while its rules have not answered, reported once a minute. A
    /// pause skips its occurrences for good, so one that is paused does not keep them for later, nor
    /// hurry to look again, and reports every look: a report before its new watermark no longer shows.
    fn no_answer(&mut self, question: &Question, now: Timestamp) -> Fired {
        let (watermark, look_again_after) =
            if question.paused { (now, RETRY_FAILED_AFTER) } else { (question.watermark, LOOK_AGAIN_AFTER) };
        let is_reported =
            !question.paused && self.reported_at.is_some_and(|at| now < crate::time::plus(at, RETRY_FAILED_AFTER));
        let failed = (!is_reported).then(|| {
            self.reported_at = Some(now);
            format!(
                "its rules have not answered for {} s (`dates`, `.on`, `.instead_on` and the window functions must \
                 not block); it fires once they answer",
                self.since.elapsed().as_secs()
            )
        });
        let next_due_at = Some(crate::time::plus(now, look_again_after));
        Fired { run: None, dropped: None, watermark, next_due_at, failed }
    }
}

/// The schedules whose rules had not answered when their firing went on.
#[derive(Debug)]
pub(crate) struct Decisions {
    within: Duration,
    late: Mutex<HashMap<String, Asked>>,
}

impl Default for Decisions {
    fn default() -> Self {
        Decisions { within: DECIDE_WITHIN, late: Mutex::default() }
    }
}

impl Decisions {
    /// What firing each of these schedules at `now` comes to, in their order, beside the watermark it was
    /// asked with.
    pub(crate) async fn decide(
        &self,
        registry: &Arc<Registry>,
        due: Vec<(String, Question)>,
        now: Timestamp,
    ) -> Vec<(String, Timestamp, Fired)> {
        let deadline = Instant::now() + self.within;
        // Pure rule-free schedules (no `.on`, `.instead_on`, schedule `.start_by`/`.finish_by`, or
        // task `.dates`) run inline without touching the blocking thread pool. Schedules with
        // product rules are all spawned before any answer is awaited so they share the wait.
        let asked: Vec<(String, Question, Result<Asked, Fired>)> = due
            .into_iter()
            .map(|(name, question)| {
                // Taken apart, because a lock taken in the `match` itself would be held through its arms.
                let earlier = self.late().remove(&name);
                let asked = match earlier {
                    Some(mut earlier) if !earlier.answer.is_finished() => {
                        let fired = earlier.no_answer(&question, now);
                        self.late().insert(name.clone(), earlier);
                        Err(fired)
                    }
                    Some(earlier) if earlier.question.is_answered_as(&question) => Ok(earlier),
                    _ => match registry.schedules.get(&name) {
                        Some(schedule) if !schedule.has_rules(registry) => Err(firing::fire(
                            registry,
                            schedule,
                            &question.overrides,
                            question.paused,
                            question.watermark,
                            now,
                        )),
                        _ => Ok(Asked::ask(registry, &name, question.clone(), now)),
                    },
                };
                (name, question, asked)
            })
            .collect();
        let mut decided = Vec::with_capacity(asked.len());
        for (name, question, asked) in asked {
            let quiet = registry
                .schedules
                .get(&name)
                .is_some_and(|schedule| registry.expires_quietly(schedule.task, Some(&schedule.name)));
            let fired = match asked {
                Err(fired) => fired,
                Ok(mut asked) => match tokio::time::timeout_at(deadline, &mut asked.answer).await {
                    Ok(Ok(fired)) => fired.settled_by(now, question.paused, quiet),
                    Ok(Err(panicked)) => Fired::could_not_fire(question.watermark, now, panicked.to_string()),
                    Err(_) => {
                        let fired = asked.no_answer(&question, now);
                        self.late().insert(name.clone(), asked);
                        fired
                    }
                },
            };
            decided.push((name, question.watermark, fired));
        }
        decided
    }

    fn late(&self) -> std::sync::MutexGuard<'_, HashMap<String, Asked>> {
        self.late.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use jiff::SignedDuration;
    use jiff::civil::Date;

    use super::*;
    use crate::schedule::daily_at;
    use crate::schedule::plan::tests::{PlanTask, build, utc};

    /// Long enough for a rule that answers at once on a busy machine.
    const WITHIN: Duration = Duration::from_millis(400);

    /// Lets a held rule answer once dropped, so a test that fails does not wait for it for good.
    struct Release(&'static AtomicBool);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    /// Asks one schedule, daily at nine with this rule, at `now`. Its watermark is at eight or, while it is
    /// paused, where the firing a minute earlier left it.
    async fn ask(decisions: &Decisions, registry: &Arc<Registry>, name: &str, now: Timestamp, paused: bool) -> Fired {
        let watermark = if paused { now - SignedDuration::from_mins(1) } else { utc(2026, 6, 2, 8, 0, 0) };
        let question = Question { watermark, paused, overrides: Vec::new() };
        decisions.decide(registry, vec![(name.to_owned(), question)], now).await.remove(0).2
    }

    async fn answered(decisions: &Decisions) {
        while decisions.late().values().any(|asked| !asked.answer.is_finished()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_late_answer_is_used_once_and_no_second_thread_is_started_for_it() {
        static HELD: AtomicBool = AtomicBool::new(true);
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn held(date: Date) -> bool {
            if date == crate::date!("2026-06-02") {
                ASKED.fetch_add(1, Ordering::SeqCst);
            }
            while HELD.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_at(crate::time!("09:00")).label("daily").on(held));
        });
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let held = Release(&HELD);
        let now = utc(2026, 6, 2, 9, 0, 0);
        let a_minute = SignedDuration::from_mins(1);

        let first = ask(&decisions, &registry, name, now, false).await;
        assert_eq!((first.run, first.watermark), (None, utc(2026, 6, 2, 8, 0, 0)), "nothing is lost");
        assert!(first.failed.unwrap().contains("have not answered"));
        let soon = now + SignedDuration::from_secs(5);
        assert_eq!(first.next_due_at, Some(soon), "its answer is still in time for a window of a minute");
        let began = Instant::now();
        let second = ask(&decisions, &registry, name, soon, false).await;
        assert_eq!((second.failed, second.watermark), (None, first.watermark), "reported once a minute");
        let third = ask(&decisions, &registry, name, now + a_minute, false).await;
        assert!(third.failed.is_some());
        assert!(began.elapsed() < WITHIN, "known to be slow, it is not waited for again");

        drop(held);
        answered(&decisions).await;
        let asked = ASKED.load(Ordering::SeqCst);
        let fired = ask(&decisions, &registry, name, now + a_minute * 2, false).await;
        assert_eq!(fired.failed, None);
        assert_eq!(fired.run.unwrap().occurrence.at, now);
        assert_eq!(fired.watermark, now + a_minute * 2, "past the failures, which ends them");
        assert_eq!(fired.next_due_at, Some(utc(2026, 6, 3, 9, 0, 0)));
        assert_eq!(ASKED.load(Ordering::SeqCst), asked, "the late answer, not a new one");
        assert!(decisions.late().is_empty());
    }

    #[tokio::test]
    async fn a_paused_schedule_that_answers_late_still_skips_its_occurrences() {
        static HELD: AtomicBool = AtomicBool::new(true);
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn held(_: Date) -> bool {
            ASKED.fetch_add(1, Ordering::SeqCst);
            while HELD.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_at(crate::time!("09:00")).label("daily").on(held));
        });
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let held = Release(&HELD);
        // Its next time comes while its rule is awaited, and is skipped like any other.
        let now = utc(2026, 6, 2, 8, 59, 30);
        assert_eq!(ask(&decisions, &registry, name, now, true).await.watermark, now, "as it begins to wait");
        let later = now + SignedDuration::from_secs(45);
        let waiting = ask(&decisions, &registry, name, later, true).await;
        assert_eq!(waiting.watermark, later, "and while it waits");
        assert!(waiting.failed.is_some(), "it still shows as failing");
        drop(held);
        answered(&decisions).await;
        let asked = ASKED.load(Ordering::SeqCst);
        let fired = ask(&decisions, &registry, name, later + SignedDuration::from_mins(1), true).await;
        assert_eq!((fired.run, fired.failed, fired.watermark), (None, None, later + SignedDuration::from_mins(1)));
        assert_eq!(ASKED.load(Ordering::SeqCst), asked, "the late answer, not a new one");
    }

    #[tokio::test]
    async fn a_rule_that_fails_late_is_tried_again_a_minute_after_it_is_reported() {
        static HELD: AtomicBool = AtomicBool::new(true);
        fn fails_late(_: Date) -> bool {
            while HELD.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("the rule panics on purpose")
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_at(crate::time!("09:00")).label("daily").on(fails_late));
        });
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let held = Release(&HELD);
        let now = utc(2026, 6, 2, 9, 0, 0);
        assert!(ask(&decisions, &registry, name, now, false).await.failed.is_some());
        drop(held);
        answered(&decisions).await;
        let later = now + SignedDuration::from_mins(2);
        let failed = ask(&decisions, &registry, name, later, false).await;
        assert!(failed.failed.unwrap().contains("on purpose"));
        assert_eq!(failed.next_due_at, Some(later + SignedDuration::from_mins(1)));
    }

    #[tokio::test]
    async fn a_late_answer_to_another_question_is_dropped() {
        static HELD: AtomicBool = AtomicBool::new(true);
        fn held(_: Date) -> bool {
            while HELD.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_at(crate::time!("09:00")).label("daily").on(held));
        });
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let held = Release(&HELD);
        let now = utc(2026, 6, 2, 9, 0, 0);
        assert!(ask(&decisions, &registry, name, now, false).await.failed.is_some());
        drop(held);
        answered(&decisions).await;
        let paused = ask(&decisions, &registry, name, now, true).await;
        assert_eq!((paused.run, paused.failed), (None, None), "paused since, so it makes no run");
    }

    #[tokio::test]
    async fn rule_free_schedules_decide_inline_and_expired_late_answers_drop_into_dropped() {
        static HELD_EVERY: AtomicBool = AtomicBool::new(true);
        fn held_every(_: Date) -> bool {
            while HELD_EVERY.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(crate::schedule::every(Duration::from_secs(60)).label("plain"));
        });
        assert!(!schedule.has_rules(&registry));
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let now = utc(2026, 6, 2, 9, 0, 0);
        let question = Question { watermark: now - SignedDuration::from_secs(30), paused: false, overrides: vec![] };
        let fired = decisions.decide(&registry, vec![(name.to_owned(), question)], now).await.remove(0).2;
        assert_eq!(fired.run.as_ref().map(|run| run.occurrence.at), Some(now));
        assert!(decisions.late().is_empty());

        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(crate::schedule::every(Duration::from_secs(60)).label("slow").on(held_every));
        });
        assert!(schedule.has_rules(&registry));
        let (registry, name) = (Arc::new(registry), schedule.name.as_str());
        let decisions = Decisions { within: WITHIN, late: Mutex::default() };
        let held = Release(&HELD_EVERY);
        let watermark = now - SignedDuration::from_secs(30);
        let question = Question { watermark, paused: false, overrides: vec![] };
        assert!(
            decisions.decide(&registry, vec![(name.to_owned(), question.clone())], now).await[0].2.failed.is_some()
        );
        drop(held);
        answered(&decisions).await;
        let late_now = now + SignedDuration::from_secs(65);
        let settled = decisions.decide(&registry, vec![(name.to_owned(), question)], late_now).await.remove(0).2;
        assert_eq!(settled.run, None, "expired 09:00 run must not be inserted at 09:01:05");
        assert_eq!(settled.dropped.as_ref().map(|d| (d.count, d.first, d.last)), Some((1, now, now)));
        assert_eq!(settled.watermark, now, "watermark stays before 09:01 so next tick catches up on 09:01");
    }
}
