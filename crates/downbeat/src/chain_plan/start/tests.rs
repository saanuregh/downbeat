//! Each case reads as its preview does, and the same start in [`Simulator`] comes out as planned.

use jiff::civil::{self, date};

use super::*;
use crate::Definition;
use crate::chain_plan::facts::held_by;
use crate::chain_plan::{Because, DependsOn};
use crate::pipeline::{HandsOver as _, LinkSpec, MapExt as _, Parents, TaskFacts as _, WhenExt as _, one_parent};
use crate::reasons::{start_why, would_follow};
use crate::rpc::types::{RunStatus, RunView, SkippedBecause};
use crate::task::Task as _;
use crate::testing::{Pause, Simulator};
use crate::units::DurationExt as _;

mod pauses;

stub_tasks! {
    minutes: () => (), archive: () => u32, load: () => (), series: () => (), cache: () => (), other: () => (),
    takes_rows: u32 => (),
}
impl Parents<u32> for archive {
    fn into_link(self) -> LinkSpec {
        one_parent(Self::NAME)
    }
}

const DAY: Date = date(2026, 12, 9);

fn next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().unwrap().at(6, 0, 0, 0)
}

fn weeks_later(date: Date) -> civil::DateTime {
    date.at(18, 0, 0, 0).checked_add(jiff::Span::new().days(20)).unwrap()
}

fn two_days_from_now(_: Date) -> civil::DateTime {
    date(2026, 12, 31).at(12, 0, 0, 0)
}

fn tonight(_: Date) -> civil::DateTime {
    date(2026, 12, 29).at(20, 0, 0, 0)
}

fn breaks(_: Date) -> bool {
    panic!("no calendar")
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn breaks_on_input(_: &u32) -> bool {
    panic!("no input")
}

fn not_that_day(date: Date) -> bool {
    date != DAY
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn many_rows(rows: &u32) -> bool {
    *rows > 0
}

/// A start of `archive` for [`DAY`], at noon on 2026-12-29.
struct Case {
    definition: fn() -> Definition,
    done: Vec<&'static str>,
    /// Which nobody lifts.
    pauses: Vec<Pause>,
    options: StartRequest,
}

impl Case {
    fn new(definition: fn() -> Definition) -> Case {
        Case { definition, done: Vec::new(), pauses: Vec::new(), options: StartRequest::default() }
    }

    fn done(mut self, task: &'static str) -> Case {
        self.done.push(task);
        self
    }

    fn with(mut self, set: impl FnOnce(&mut StartRequest)) -> Case {
        set(&mut self.options);
        self
    }

    /// What becomes of the started task, when it would not just run, and what the preview says of the rest,
    /// once the simulator agrees.
    async fn says(self) -> (Option<String>, Vec<String>) {
        let registry = Arc::new(Registry::build((self.definition)()).unwrap());
        let mut sim = Simulator::stubbed((self.definition)(), date(2026, 12, 29).at(12, 0, 0, 0)).unwrap();
        sim.stub_ok(archive, 5);
        for task in &self.done {
            sim.start(*task, Value::Null).for_date(DAY).ignore_conditions().without_children().await.unwrap();
        }
        sim.run_until_idle().await;
        let before = sim.runs().len();

        let zone = registry.zone.clone();
        let start = StartOf {
            registry,
            task: archive::NAME,
            input: Value::Null,
            options: self.options.clone(),
            schedule: None,
        };
        let wanted = Wanted::of(&start.route().unwrap(), false).unwrap();
        let mut facts = Facts::default();
        facts.done.extend(self.done.iter().filter(|task| wanted.on_dates.contains(task)).map(|task| (*task, DAY)));
        facts.within.extend(wanted.within.iter().filter(|(task, _)| self.done.contains(task)));
        facts.paused = held_by(&self.pauses, &wanted.tasks);
        for pause in &self.pauses {
            sim.pause(pause.clone()).unwrap();
        }
        let due = self.options.wait_until.map_or(sim.now(), |at| at.max(sim.now()));
        let rows = start.rows(&facts, DAY, due).unwrap();

        let started = sim.start(archive, ()).for_date(DAY);
        let started = if self.options.dry_run { started.dry_run() } else { started };
        let started = if self.options.without_children { started.without_children() } else { started };
        let started = if self.options.ignore_conditions { started.ignore_conditions() } else { started };
        let started = match self.options.wait_until {
            Some(at) => started.wait_until(at),
            None => started,
        };
        started.await.unwrap();
        sim.advance_by(1.minutes()).await;
        let soon = sim.runs().split_off(before);
        // Past every `start_within`.
        sim.advance_by(2.days()).await;
        let later = sim.runs().split_off(before);
        for row in &rows {
            let of = |runs: &[RunView]| {
                let run = runs.iter().find(|run| run.task == row.task);
                run.map(|run| (run.status, run.skipped_because, run.expired_quietly))
            };
            let (soon, later) = (of(&soon), of(&later));
            let quietly = row.expiry.as_ref().is_some_and(|expiry| !expiry.alerts) && !self.options.dry_run;
            let expired = Some((RunStatus::Expired, None, quietly));
            // What a pause holds stays queued until it expires; so does a run that waits.
            let queued = soon.is_some_and(|(status, ..)| status == RunStatus::Queued);
            if !self.pauses.is_empty() {
                let as_planned = match row.verdict.depends_on() {
                    Some(DependsOn::Paused { surely: true, .. }) => queued && later == expired,
                    Some(DependsOn::Paused { surely: false, .. }) => !queued || later == expired,
                    _ => !queued || matches!(row.verdict, Verdict::Waits(..)),
                };
                assert!(as_planned, "{}: planned {row:?}, was {soon:?}, then {later:?}", row.task);
            }
            let agrees = match &row.verdict {
                Verdict::Runs => later == Some((RunStatus::Succeeded, None, false)),
                // The pause is checked above.
                Verdict::May(_) | Verdict::MayBeBlocked(DependsOn::Paused { .. }, _) => true,
                Verdict::Waits(None, _) => soon == Some((RunStatus::Queued, None, false)) && later == expired,
                Verdict::Waits(Some(_), _) => soon.is_none_or(|(status, ..)| status != RunStatus::Succeeded),
                Verdict::Expires(_) => later.is_none() || later == expired,
                Verdict::Skipped(Because::NeedNotMet(_)) => {
                    later == Some((RunStatus::Skipped, Some(SkippedBecause::NeedNotMet), false))
                }
                Verdict::Skipped(_) => later.is_some_and(|(status, ..)| status == RunStatus::Skipped),
                Verdict::NotReached(_) => later.is_none(),
                Verdict::Fails(_) => later.is_some_and(|(status, ..)| status == RunStatus::Failed),
                Verdict::MayBeBlocked(..) => later.is_none_or(|(status, ..)| status == RunStatus::Skipped),
                Verdict::Blocked(_) | Verdict::LeftOut => false,
            };
            assert!(agrees, "{}: planned {row:?}, was {soon:?}, then {later:?}", row.task);
        }
        let own = (rows[0].verdict != Verdict::Runs).then(|| start_why(&rows[0], DAY, &zone)).flatten();
        (own, would_follow(&rows[1..], DAY, &zone))
    }

    async fn says_after(self) -> Vec<String> {
        let (own, after) = self.says().await;
        assert_eq!(own, None, "the started task just runs");
        after
    }
}

fn files() -> Definition {
    Definition::new("UTC").pipeline("files", |p| {
        p.task(minutes);
        p.task(archive);
        p.task(load)
            .after(archive.when_changed())
            .waits_for(minutes.done_on_same_date())
            .start_within(6.hours())
            .expire_quietly();
        p.task(series).after(load).start_by(next_morning);
        p.task(cache).after(load);
    })
}

const WAITS: &str = "load would wait for minutes. minutes has no success on record for 2026-12-09, and nothing is \
                     running it. Once it succeeds, load goes on by itself. Otherwise it expires after 6h, without an \
                     alert.";

#[tokio::test]
async fn a_follower_waits_for_what_nothing_is_running_until_it_expires() {
    let late = "series would expire: its latest start was 2026-12-10 06:00 (next_morning); it alerts.";
    assert_eq!(Case::new(files).says_after().await, [WAITS, "cache may run: follows load.", late]);
    let ready = Case::new(files).done("minutes").says_after().await;
    assert_eq!(ready, ["When it succeeds, load and cache would run.", late]);
}

#[tokio::test]
async fn ignored_conditions_lift_the_followers_dates_and_deadlines_but_not_their_waits() {
    let ignoring = |case: Case| case.with(|options| options.ignore_conditions = true);
    let said = ignoring(Case::new(files)).says_after().await;
    assert_eq!(said, [WAITS, "cache may run: follows load.", "series may run: follows load."]);

    let definition = || {
        Definition::new("UTC").pipeline("dates", |p| {
            p.task(archive).dates(not_that_day);
            p.task(load).after(archive).dates(not_that_day);
        })
    };
    assert_eq!(ignoring(Case::new(definition)).says_after().await, ["When it succeeds, load would run."]);
    let (own, after) = Case::new(definition).says().await;
    assert_eq!(own.as_deref(), Some("Not one of not_that_day"));
    assert_eq!(after, ["load would not be reached: follows archive."]);
}

#[tokio::test]
async fn a_need_that_is_not_met_skips_the_follower_for_good() {
    let definition = || {
        Definition::new("UTC").pipeline("needs", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(load).after(archive).needs(minutes.done_on_same_date()).waits_for(other.done_on_same_date());
            p.task(other);
            p.task(cache).after(load);
            p.task(series).after(archive).needs(archive.done_within(1.hours()));
        })
    };
    assert_eq!(
        Case::new(definition).says_after().await,
        [
            "load would be skipped, as it needs minutes. minutes has no success on record for 2026-12-09. load does \
             not go on by itself once it has one.",
            "cache would not be reached: follows load.",
            "series may run: only once archive has succeeded.",
        ]
    );
}

#[tokio::test]
async fn a_wait_ends_at_a_deadline_that_comes_first_and_an_output_may_stop_it_before() {
    let definition = || {
        Definition::new("UTC").pipeline("rows", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(load)
                .after(archive.when(many_rows).with_input(()))
                .waits_for(minutes.done_on_same_date())
                .start_by(weeks_later);
        })
    };
    let said = Case::new(definition).says_after().await;
    let expected = "load may wait for minutes. Only when many_rows is true of what archive hands over. minutes has no \
                    success on record for 2026-12-09, and nothing is running it. Once it succeeds, load goes on by \
                    itself. Otherwise it expires at 2026-12-29 18:00 (weeks_later), with an alert.";
    assert_eq!(said, [expected]);
}

#[tokio::test]
async fn a_wait_for_a_task_beside_it_holds_but_not_in_a_dry_run() {
    let definition = || {
        Definition::new("UTC").pipeline("beside", |p| {
            p.task(archive);
            p.task(minutes).after(archive);
            p.task(load).after(archive).waits_for(minutes.done_on_same_date());
        })
    };
    let both = Case::new(definition).says_after().await;
    assert_eq!(both, ["When it succeeds, load and minutes would run."]);
    let dry = Case::new(definition).with(|options| options.dry_run = true).says_after().await;
    assert_eq!(dry.len(), 2, "{dry:?}");
    let counts = "load would wait for minutes. minutes has no success on record for 2026-12-09, and a dry run does not \
                  give it one. Once it succeeds in a real run, load goes on by itself. Otherwise it expires after 1d, \
                  without an alert.";
    assert_eq!(dry[1], counts);
    let alone = Case::new(definition).with(|options| options.without_children = true).says_after().await;
    assert!(alone.is_empty(), "{alone:?}");
}

#[tokio::test]
async fn the_started_task_waits_or_expires_by_its_own_rules() {
    let definition = || {
        Definition::new("UTC").pipeline("own", |p| {
            p.task(minutes);
            p.task(archive).waits_for(minutes.done_on_same_date());
            p.task(load).after(archive);
        })
    };
    let (own, after) = Case::new(definition).says().await;
    let until = "2026-12-30 12:00 (start_within: 1d)";
    assert_eq!(own, Some(format!("For minutes, until {until}")));
    assert_eq!(after, ["load may run: follows archive."]);

    let definition = || {
        Definition::new("UTC").pipeline("own", |p| {
            p.task(archive).start_by(next_morning);
            p.task(load).after(archive);
        })
    };
    let (own, after) = Case::new(definition).says().await;
    assert_eq!(own.as_deref(), Some("Its latest start was 2026-12-10 06:00 (next_morning); it alerts"));
    assert_eq!(after, ["load would not be reached: follows archive."]);
}

#[tokio::test]
async fn a_rule_of_a_follower_that_fails_keeps_nobody_from_starting() {
    let definition = || {
        Definition::new("UTC").pipeline("breaks", |p| {
            p.task(archive);
            p.task(load).after(archive).dates(breaks);
            p.task(cache).after(load);
            p.task(series).after(archive);
            p.task(takes_rows).after(archive.with_input(5)).accepts(breaks_on_input);
        })
    };
    let said = Case::new(definition).says_after().await;
    assert_eq!(said[0], "When it succeeds, series would run.");
    assert!(said.iter().any(|line| line.starts_with("takes_rows would fail: a rule failed: ")), "{said:?}");
    assert!(said[1].starts_with("load would fail: a rule failed: ") && said[1].contains("no calendar"), "{said:?}");
    assert_eq!(said[2], "cache would not be reached: follows load.");
}

#[tokio::test]
async fn a_follower_whose_time_comes_after_its_start_within_expires() {
    let definition = || {
        Definition::new("UTC").pipeline("later", |p| {
            p.task(archive);
            p.task(load).after(archive).not_before(two_days_from_now);
            p.task(series).after(archive).not_before(tonight);
            // Made only tonight, so its day is not over by its time.
            p.task(cache).after(series).not_before(two_days_from_now).start_within(47.hours());
        })
    };
    let late = "load would expire: its time comes after its start_within of 1d has passed, unless the tasks before it end \
                after 2026-12-30 12:00; it alerts.";
    let tonight = "series may run: not before its time (tonight).";
    let unsure = "cache may run: not before its time (two_days_from_now).";
    assert_eq!(Case::new(definition).says_after().await, [late, tonight, unsure]);
}

#[tokio::test]
async fn a_wait_says_what_the_run_must_get_past_before_it() {
    let definition = || {
        Definition::new("UTC").pipeline("before", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(other).after(archive);
            p.task(load).after(archive).needs(other.done_on_same_date()).waits_for(minutes.done_on_same_date());
            p.task(series).after(archive).not_before(tonight).waits_for(minutes.done_on_same_date());
        })
    };
    let said = Case::new(definition).says_after().await;
    assert!(said[1].starts_with("load may wait for minutes. Only once other has succeeded. "), "{said:?}");
    assert!(said[2].starts_with("series may wait for minutes. Not before its time (tonight). "), "{said:?}");
}

/// A need is asked once the run's time has come and its parents have succeeded, which may be hours from now.
#[tokio::test]
async fn a_need_that_is_asked_later_may_be_met_by_then() {
    let definition = || {
        Definition::new("UTC").pipeline("later", |p| {
            p.task(minutes);
            p.task(other);
            p.task(archive);
            p.task(load).after(archive).not_before(tonight).needs(minutes.done_on_same_date());
            p.task(cache).after(load);
            p.task(series).after(load).needs(other.done_on_same_date());
        })
    };
    let lacks = |task: &str| format!("{task} has no success on record for 2026-12-09.");
    let expected = [
        format!(
            "load may be skipped, as it needs minutes. Not before its time (tonight). {} load is skipped unless it has \
             one by then.",
            lacks("minutes")
        ),
        "cache may run: follows load.".to_owned(),
        format!(
            "series may be skipped, as it needs other. Only where load succeeds. {} series is skipped unless it has one \
             by then.",
            lacks("other")
        ),
    ];
    assert_eq!(Case::new(definition).says_after().await, expected);

    let definition = || {
        Definition::new("UTC").pipeline("own", |p| {
            p.task(minutes);
            p.task(archive).not_before(tonight).needs(minutes.done_on_same_date());
            p.task(load).after(archive);
        })
    };
    let (own, after) = Case::new(definition).says().await;
    assert_eq!(own.as_deref(), Some("Not before its time (tonight); then it needs minutes"));
    assert_eq!(after, ["load may run: follows archive."]);

    // A start that waits itself has everything asked that much later.
    let definition = || {
        Definition::new("UTC").pipeline("waits", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(load).after(archive).needs(minutes.done_on_same_date());
            p.task(series).after(archive).waits_for(minutes.done_on_same_date());
        })
    };
    let wait_until = |at: &str| {
        let at = at.parse().unwrap();
        Case::new(definition).with(|options| options.wait_until = Some(at))
    };
    let said = wait_until("2026-12-29T18:00:00Z").says_after().await;
    assert!(
        said[0].starts_with("load may be skipped, as it needs minutes. Not before its time (wait_until). "),
        "{said:?}"
    );
    assert!(said[1].starts_with("series may wait for minutes. Not before its time (wait_until). "), "{said:?}");
    let said = wait_until("2026-12-29T06:00:00Z").says_after().await;
    assert!(said[0].starts_with("load would be skipped") && said[1].starts_with("series would wait"), "{said:?}");
}

/// `load` is made only once `archive`, which waits for `minutes` too, has succeeded.
#[tokio::test]
async fn what_a_task_before_it_waits_for_is_not_said_again_of_the_next() {
    let definition = || {
        Definition::new("UTC").pipeline("same", |p| {
            p.task(minutes);
            p.task(archive).waits_for(minutes.done_on_same_date());
            p.task(load).after(archive).waits_for(minutes.done_on_same_date());
            p.task(cache).after(load).needs(minutes.done_on_same_date());
        })
    };
    let (own, after) = Case::new(definition).says().await;
    assert_eq!(own.as_deref(), Some("For minutes, until 2026-12-30 12:00 (start_within: 1d)"));
    assert_eq!(after, ["load may run: follows archive.", "cache may run: follows load."]);

    // One that ignores its conditions says nothing of what comes after it.
    let ignoring = Case::new(definition).with(|options| options.ignore_conditions = true).says_after().await;
    assert!(ignoring[0].starts_with("load would wait for minutes. "), "{ignoring:?}");
    assert_eq!(ignoring[1], "cache may run: follows load.");
}

#[tokio::test]
async fn recent_work_may_be_too_old_by_the_time_a_start_waits_until() {
    let definition = || {
        Definition::new("UTC").pipeline("lapses", |p| {
            p.task(other);
            p.task(archive);
            p.task(load).after(archive).needs(other.done_within(1.hours()));
        })
    };
    let case = || Case::new(definition).done("other");
    assert_eq!(case().says_after().await, ["When it succeeds, load would run."]);
    let later = Some("2026-12-29T18:00:00Z".parse().unwrap());
    let said = case().with(|options| options.wait_until = later).says_after().await;
    assert_eq!(said, ["load may run: only if other has succeeded within 1h when it starts."]);
}

#[tokio::test]
async fn needs_of_two_kinds_are_each_said_as_they_are() {
    let definition = || {
        Definition::new("UTC").pipeline("kinds", |p| {
            p.task(minutes);
            p.task(other);
            p.task(archive);
            p.task(load).after(archive).needs(minutes.done_on_same_date()).needs(other.done_within(1.hours()));
            p.task(series)
                .after(archive)
                .needs(other.done_on_same_date())
                .needs(minutes.done_on_same_date())
                .needs(other.done_within(1.hours()));
        })
    };
    let said = Case::new(definition).says_after().await;
    let both = "load would be skipped, as it needs minutes and other. minutes has no success on record for \
                2026-12-09, and other has no success within 1h. load does not go on by itself once they have one.";
    assert!(said.iter().any(|line| line == both), "{said:?}");
    let twice = "series would be skipped, as it needs other and minutes. other and minutes have no success on record \
                 for 2026-12-09, and other has no success within 1h. series does not go on by itself once they have one.";
    assert!(said.iter().any(|line| line == twice), "{said:?}");
}

/// What may be met by the time a start waits until does not hide what may have lapsed by then.
#[test]
fn recent_work_that_may_lapse_is_said_before_a_task_under_way() {
    let definition = Definition::new("UTC").pipeline("lapses", |p| {
        p.task(other);
        p.task(minutes);
        p.task(archive).needs(other.done_within(1.hours())).waits_for(minutes.done_on_same_date());
    });
    let registry = Arc::new(Registry::build(definition).unwrap());
    let later: Timestamp = "2026-12-29T18:00:00Z".parse().unwrap();
    let options = StartRequest { wait_until: Some(later), ..StartRequest::default() };
    let start = StartOf { registry, task: archive::NAME, input: Value::Null, options, schedule: None };
    let mut facts = Facts::default();
    facts.within.insert(("other", 1.hours()));
    facts.under_way.insert(("minutes", DAY));
    let rows = start.rows(&facts, DAY, later).unwrap();
    assert_eq!(rows[0].verdict, Verdict::May(DependsOn::Lately("other", 1.hours())));
}

/// `archive` needs a recent `load`, which follows it, and `cache` a recent `series`, beside it.
#[test]
fn a_need_for_recent_work_may_be_met_by_a_task_beside_it_or_a_run_under_way() {
    let definition = Definition::new("UTC").pipeline("recent", |p| {
        p.task(archive).needs(load.done_within(1.days()));
        p.task(load).after(archive);
        p.task(series).after(archive);
        p.task(cache).after(archive).needs(series.done_within(1.hours()));
    });
    let registry = Arc::new(Registry::build(definition).unwrap());
    let options = StartRequest::default();
    let start = StartOf { registry, task: archive::NAME, input: Value::Null, options, schedule: None };
    let now = "2026-12-29T12:00:00Z".parse().unwrap();
    let verdicts = |facts: &Facts| {
        let rows = start.rows(facts, DAY, now).unwrap();
        rows.into_iter().map(|row| (row.task, row.verdict)).collect::<Vec<_>>()
    };
    let mut facts = Facts::default();
    facts.under_way.insert(("load", DAY));
    let (once, follows) = (|task| Verdict::May(DependsOn::Other(task)), Verdict::May(DependsOn::Parent("archive")));
    let expected =
        [("archive", once("load")), ("cache", once("series")), ("load", follows.clone()), ("series", follows)];
    assert_eq!(verdicts(&facts), expected);

    facts.within.insert(("load", 1.days()));
    assert_eq!(verdicts(&facts)[1], ("cache", once("series")));
}
