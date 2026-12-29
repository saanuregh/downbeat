//! Each case reads as its preview does, and, for what the plan is sure of, the same backfill in
//! [`Simulator`] comes out as planned.

use jiff::civil::{self, date};
use serde_json::Value;

use super::*;
use crate::Definition;
use crate::backfill::choices::Choices;
use crate::chain_plan::facts::{Wanted, held_by};
use crate::chain_plan::{Because, DependsOn, Verdict};
use crate::pipeline::{HandsOver as _, LinkSpec, MapExt as _, Parents, TaskFacts as _, WhenExt as _, one_parent};
use crate::reasons::would_backfill;
use crate::rpc::types::{BackfillState, RunStatus, SkippedBecause};
use crate::task::{Queue, Task as _};
use crate::testing::{Pause, Simulator};
use crate::units::DurationExt as _;

stub_tasks! {
    minutes: () => (), archive: () => u32, load: () => (), series: () => (), cache: () => (),
    report: u32 => (), newest: () => (), other: () => (),
}
impl Parents<u32> for archive {
    fn into_link(self) -> LinkSpec {
        one_parent(Self::NAME)
    }
}

const FIRST: Date = date(2026, 12, 1);
const LAST: Date = date(2026, 12, 4);

fn next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().unwrap().at(6, 0, 0, 0)
}

fn evening(date: Date) -> civil::DateTime {
    date.at(18, 0, 0, 0)
}

fn even_days(date: Date) -> bool {
    date.day() % 2 == 0
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn many_rows(rows: &u32) -> bool {
    *rows > 0
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn no_rows(rows: &u32) -> bool {
    *rows == 0
}

/// One backfill of `archive` over [`FIRST`] to [`LAST`], at noon on `LAST`.
struct Case {
    definition: fn() -> Definition,
    done: Vec<(&'static str, Date)>,
    /// Paused when the backfill starts, and then resumed one by one, a minute apart.
    pauses: Vec<Pause>,
    continue_on_failure: bool,
    choices: Choices,
}

impl Case {
    fn new(definition: fn() -> Definition) -> Case {
        Case {
            definition,
            done: Vec::new(),
            pauses: Vec::new(),
            continue_on_failure: false,
            choices: Choices::default(),
        }
    }

    fn done(mut self, task: &'static str, dates: impl IntoIterator<Item = Date>) -> Case {
        self.done.extend(dates.into_iter().map(|date| (task, date)));
        self
    }

    fn run_first(mut self, task: &str) -> Case {
        self.choices.run_first.push(task.to_owned());
        self
    }

    fn ignore_conditions_of(mut self, task: &str) -> Case {
        self.choices.ignore_conditions_of.push(task.to_owned());
        self
    }

    fn leave_out(mut self, task: &str) -> Case {
        self.choices.leave_out.push(task.to_owned());
        self
    }

    /// The preview's sentences after the first, once the simulator agrees with the plan.
    async fn says(self) -> Vec<String> {
        let registry = Registry::build((self.definition)()).unwrap();
        let mut sim = Simulator::stubbed((self.definition)(), LAST.at(12, 0, 0, 0)).unwrap();
        sim.stub_ok(archive, 5);
        for (task, date) in &self.done {
            sim.start(*task, Value::Null).for_date(*date).ignore_conditions().without_children().await.unwrap();
        }
        sim.run_until_idle().await;

        let task = registry.task("archive").unwrap();
        self.choices.refuse(&registry, task).unwrap();
        let route = Route::of_backfill(&registry, task, Value::Null, &self.choices);
        let wanted = Wanted::of(&route, false).unwrap();
        let mut facts = Facts { paused: held_by(&self.pauses, &wanted.tasks), ..Facts::default() };
        facts.done.extend(self.done.iter().filter(|(task, _)| wanted.on_dates.contains(task)));
        for (task, same) in wanted.newest {
            if let Some(date) = self.done.iter().filter(|(done, _)| *done == task).map(|(_, date)| *date).max() {
                facts.newest.insert((task, same), date);
            }
        }
        let dates: Vec<Date> = crate::dates::days_through(FIRST, LAST).collect();
        let plan = plan(&registry, &route, &dates, &facts, sim.now()).unwrap();
        let paused = std::mem::take(&mut facts.paused);
        let mut one_by_one = Vec::new();
        for &date in &dates {
            let day = super::plan(&registry, &route, &[date], &facts, sim.now()).unwrap();
            one_by_one.extend(day.rows.into_iter().map(|row| (date, row.task, row.verdicts[0].0.clone())));
        }

        let before = sim.runs().len();
        for pause in &self.pauses {
            sim.pause(pause.clone()).unwrap();
        }
        let mut backfill = sim.backfill(archive, FIRST..=LAST).continue_on_failure();
        for task in &self.choices.run_first {
            backfill = backfill.run_first(task.as_str());
        }
        for task in &self.choices.ignore_conditions_of {
            backfill = backfill.ignore_conditions_of(task.as_str());
        }
        for task in &self.choices.leave_out {
            backfill = backfill.leave_out(task.as_str());
        }
        let backfill = backfill.await.unwrap();
        let mut held: Vec<(String, Date)> = Vec::new();
        for pause in &self.pauses {
            sim.advance_by(1.minutes()).await;
            let queued = sim.runs().split_off(before).into_iter().filter(|run| run.status == RunStatus::Queued);
            for run in queued.map(|run| (run.task, run.for_date)) {
                if !held.contains(&run) {
                    held.push(run);
                }
            }
            sim.resume(pause.clone()).unwrap();
        }
        // They then come out as they do without a pause. One that is blocked is skipped only then.
        for row in &plan.rows {
            let on = |of: fn(&Verdict) -> bool| -> usize {
                row.verdicts.iter().filter(|(verdict, _)| of(verdict)).map(|(_, dates)| dates).sum()
            };
            let surely = on(|verdict| matches!(verdict, Verdict::May(DependsOn::Paused { surely: true, .. })));
            let perhaps = on(|verdict| matches!(verdict, Verdict::May(DependsOn::Paused { .. })));
            let blocked = paused.contains_key(row.task) && on(|verdict| matches!(verdict, Verdict::Blocked(_))) > 0;
            let was = held.iter().filter(|(task, _)| task == row.task).count();
            assert!(
                (surely..=perhaps + usize::from(blocked)).contains(&was),
                "{}: planned {:?}, held {held:?}",
                row.task,
                row.verdicts
            );
        }
        sim.advance_until(|sim| sim.backfill_state(backfill) != BackfillState::Running, 4.days()).await;
        let runs = sim.runs().split_off(before);
        for (date, task, verdict) in one_by_one {
            let ended = runs.iter().find(|run| run.task == task && run.for_date == date);
            let ended = ended.map(|run| (run.status, run.skipped_because));
            let agrees = match verdict {
                Verdict::Runs => ended == Some((RunStatus::Succeeded, None)),
                Verdict::May(_) => true,
                Verdict::Skipped(Because::Done) | Verdict::NotReached(_) | Verdict::LeftOut => ended.is_none(),
                Verdict::Skipped(_) => ended.is_some_and(|(status, because)| {
                    status == RunStatus::Skipped && because != Some(SkippedBecause::NeedNotMet)
                }),
                Verdict::Expires(_) => ended == Some((RunStatus::Expired, None)),
                Verdict::Blocked(_) => ended == Some((RunStatus::Skipped, Some(SkippedBecause::NeedNotMet))),
                Verdict::Waits(..) | Verdict::Fails(_) => false,
                Verdict::MayBeBlocked(..) => ended.is_none_or(|(status, _)| status == RunStatus::Skipped),
            };
            assert!(agrees, "{task} for {date}: planned {verdict:?}, ended {ended:?}");
        }

        let mut said = would_backfill("archive", (FIRST, LAST), &plan, self.continue_on_failure, &registry.zone);
        let first = said.remove(0);
        let range = "from 2026-12-01 to 2026-12-04, one date at a time, oldest first.";
        assert_eq!(first, format!("Would run archive for each of its 4 dates {range}"));
        said
    }
}

fn all_dates() -> impl Iterator<Item = Date> {
    crate::dates::days_through(FIRST, LAST)
}

fn files() -> Definition {
    Definition::new("UTC").pipeline("files", |p| {
        p.task(minutes);
        p.task(archive);
        p.task(load).after(archive.when_changed()).waits_for(minutes.done_on_same_date());
        p.task(series).after(load).start_by(next_morning);
        p.task(cache).after(load);
    })
}

#[tokio::test]
async fn a_task_that_waits_for_one_nothing_runs_is_blocked_with_what_follows_it() {
    assert_eq!(
        Case::new(files).says().await,
        [
            "load would be blocked on all 4 dates: it waits for minutes, which has no success on record, and this \
             backfill would not run it.",
            "cache would not be reached on all 4 dates: follows load.",
            "series would not be reached on all 4 dates: follows load.",
            "It would stop at 2026-12-01, the first date that is not done.",
        ]
    );
    let some = Case { continue_on_failure: true, ..Case::new(files).done("minutes", [FIRST]) };
    let said = some.says().await;
    assert_eq!(said.last().unwrap(), "It would go on, and end failed: 3 of 4 dates are not done.");
}

#[tokio::test]
async fn a_follower_past_its_latest_start_is_skipped_for_the_dates_it_is_too_late_for() {
    assert_eq!(
        Case::new(files).done("minutes", all_dates()).says().await,
        [
            "load would run on all 4 dates.",
            "cache would run on all 4 dates.",
            "series would be skipped on 3 of 4 dates: too late, as its latest start has passed (next_morning).",
            "series would run on 1 of 4 dates.",
        ]
    );
}

#[tokio::test]
async fn what_an_output_decides_is_not_promised() {
    let redone = Case::new(files).done("minutes", all_dates()).done("load", [FIRST]);
    let said = redone.says().await;
    let where_changed =
        "load may run on 1 of 4 dates: only where archive hands over something new, as it has succeeded before.";
    assert_eq!(said[..2], [where_changed, "load would run on 3 of 4 dates."]);
    assert!(said.contains(&"cache may run on 1 of 4 dates: follows load.".to_owned()), "{said:?}");

    let definition = || {
        Definition::new("UTC").pipeline("rows", |p| {
            p.task(archive);
            p.task(load).after(archive.when(many_rows).with_input(()));
            p.task(report).after(archive).accepts(many_rows);
            p.task(cache).after(report);
        })
    };
    assert_eq!(
        Case::new(definition).says().await,
        [
            "load may run on all 4 dates: only when many_rows is true of what archive hands over.",
            "report may run on all 4 dates: only for an input many_rows accepts.",
            "cache may run on all 4 dates: follows report.",
        ]
    );
}

#[tokio::test]
async fn a_task_an_output_may_stop_before_its_wait_is_not_surely_blocked() {
    let definition = || {
        Definition::new("UTC").pipeline("rows", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(load).after(archive.when(many_rows).with_input(())).waits_for(minutes.done_on_same_date());
            p.task(series).after(archive.when(no_rows).with_input(())).waits_for(minutes.done_on_same_date());
            p.task(report).after(archive.when(many_rows));
            p.task(cache).after(report).needs(minutes.done_on_same_date());
        })
    };
    let lacks = "waits for minutes, which has no success on record, and this backfill would not run it.";
    assert_eq!(
        Case::new(definition).says().await,
        [
            format!(
                "load may be blocked on all 4 dates: only when many_rows is true of what archive hands over; then it \
                 {lacks}"
            ),
            "report may run on all 4 dates: only when many_rows is true of what archive hands over.".to_owned(),
            format!(
                "cache may be blocked on all 4 dates: only where report succeeds; then it {}",
                lacks.replace("waits for", "needs")
            ),
            format!(
                "series may be blocked on all 4 dates: only when no_rows is true of what archive hands over; then it \
                 {lacks}"
            ),
        ]
    );
}

#[tokio::test]
async fn a_followers_own_dates_time_and_latest_date_decide_too() {
    let definition = || {
        Definition::new("UTC").pipeline("rules", |p| {
            p.task(archive);
            p.task(load).after(archive).dates(even_days);
            p.task(cache).after(archive).not_before(evening);
            p.task(newest).after(archive).latest_date_only();
            p.task(other).after(archive).off_if(true, "not here");
        })
    };
    assert_eq!(
        Case::new(definition).done("newest", [date(2026, 12, 3)]).says().await,
        [
            "cache would run on 3 of 4 dates.",
            "cache may run on 1 of 4 dates: not before its time (evening).",
            "load would be skipped on 2 of 4 dates: not one of even_days.",
            "load would run on 2 of 4 dates.",
            "newest would be skipped on 2 of 4 dates: only the latest date runs, and 2026-12-03 has run.",
            "newest would run on 2 of 4 dates.",
        ]
    );
}

#[tokio::test]
async fn the_backfills_own_task_expires_past_its_latest_start_and_stops_it() {
    let definition = || {
        Definition::new("UTC").pipeline("late", |p| {
            p.task(archive).start_by(next_morning);
            p.task(load).after(archive);
        })
    };
    let said = Case::new(definition).says().await;
    assert_eq!(said[0], "archive would expire on 3 of 4 dates: its latest start has passed (next_morning).");
    assert_eq!(said.last().unwrap(), "It would stop at 2026-12-01, the first date that is not done.");
}

#[tokio::test]
async fn a_task_this_backfill_runs_meets_a_wait_or_an_earlier_need() {
    let definition = || {
        Definition::new("UTC").pipeline("beside", |p| {
            p.task(minutes).dates(even_days);
            p.task(archive);
            p.task(load).after(archive);
            // Before it in the chain, so it has surely succeeded by then.
            p.task(series).after(load).needs(archive.done_on_same_date());
            // Beside it: the wait lasts until it has; the need is asked once.
            p.task(cache).after(archive).waits_for(load.done_on_same_date());
            p.task(newest).after(archive).needs(load.done_on_same_date());
            p.task(other).after(archive).needs(minutes.done_on_same_date()).needs(report.done_on_same_date());
            p.task(report).after(archive.when(many_rows));
        })
    };
    assert_eq!(
        Case::new(definition).says().await,
        [
            "cache would run on all 4 dates.",
            "load would run on all 4 dates.",
            "series would run on all 4 dates.",
            "newest may run on all 4 dates: only once load has succeeded.",
            "other may run on 2 of 4 dates: only once report has succeeded.",
            "other would be blocked on 2 of 4 dates: it needs minutes, which has no success on record, and this \
             backfill would not run it.",
            "report may run on all 4 dates: only when many_rows is true of what archive hands over.",
            "It would stop at 2026-12-02, the first date that is not done.",
        ]
    );
}

#[tokio::test]
async fn a_task_can_lack_more_than_one_thing() {
    let definition = || {
        Definition::new("UTC").pipeline("lacking", |p| {
            p.task(minutes);
            p.task(other);
            p.task(series);
            p.task(archive);
            p.task(load)
                .after(archive)
                .needs(minutes.done_on_same_date())
                .needs(other.done_within(1.hours()))
                .waits_for(series.done_on_same_date());
        })
    };
    assert_eq!(
        Case::new(definition).says().await[0],
        "load would be blocked on all 4 dates: it needs minutes and waits for series, which have no success on record, \
         and this backfill would not run them; it needs other done within 1h, which it is not now."
    );
}

/// A backfill redoes past dates, so its own successes do not count as lately done.
#[tokio::test]
async fn a_need_for_recent_work_is_not_met_by_the_backfill_itself() {
    let definition = || {
        Definition::new("UTC").pipeline("recent", |p| {
            p.task(archive);
            p.task(load).after(archive).needs(archive.done_within(1.hours()));
        })
    };
    assert_eq!(
        Case::new(definition).says().await[0],
        "load would be blocked on all 4 dates: it needs archive done within 1h, which it is not now."
    );
}

#[tokio::test]
async fn a_pause_holds_a_task_on_the_first_date_it_comes_to() {
    let definition = || {
        Definition::new("UTC").pipeline("held", |p| {
            p.task(minutes);
            p.task(archive);
            p.task(load).after(archive).start_within(6.hours());
            p.task(cache).after(load);
        })
    };
    let case = Case { pauses: vec![Pause::Task("load".to_owned())], ..Case::new(definition) };
    let held = "load would be held on 1 of 4 dates: it is paused by ops until resumed (disk full); its run expires if \
                held for 6h.";
    let rest = [
        "load would run on 3 of 4 dates.",
        "cache may run on 1 of 4 dates: follows load.",
        "cache would run on 3 of 4 dates.",
    ];
    let said = case.says().await;
    assert_eq!((said[0].as_str(), &said[1..]), (held, &rest.map(str::to_owned)[..]));
    // A task that is blocked is asked about, paused or not.
    let blocked = Case { pauses: vec![Pause::Task("load".to_owned())], ..Case::new(files) }.says().await;
    assert!(blocked[0].starts_with("load would be blocked on all 4 dates: "), "{blocked:?}");

    // What is paused holds the first run of all, so no other.
    let everything = Case { pauses: vec![Pause::All], ..Case::new(files).run_first("minutes") }.says().await;
    let held = "minutes would be held on 1 of 4 dates: everything is paused by ops until resumed (disk full); its run \
                expires if held for 1d.";
    assert_eq!(everything[0], held);
    assert!(everything[1..].iter().all(|line| !line.contains("held")), "{everything:?}");
}

/// Each pause holds one date's run, whatever else held one before it.
#[tokio::test]
async fn two_pauses_of_a_chain_each_hold_one_date() {
    const SLOW: Queue = Queue::named("slow");
    let task = |name: &str| Pause::Task(name.to_owned());
    let definition = || {
        Definition::new("UTC").pipeline("held", |p| {
            p.task(minutes);
            p.task(archive).queue(SLOW);
            p.task(load).after(archive).waits_for(minutes.done_on_same_date());
            p.task(cache).after(load);
        })
    };
    let of_cache =
        |said: Vec<String>| -> Vec<String> { said.into_iter().filter(|line| line.starts_with("cache ")).collect() };
    let once = [
        "cache may be held on 1 of 4 dates: it is paused by ops until resumed (disk full); its run expires if held \
         for 1d.",
        "cache would run on 3 of 4 dates.",
    ];
    let by_its_queue = Case::new(definition).done("minutes", all_dates());
    let by_its_queue = Case { pauses: vec![Pause::Queue("slow".to_owned()), task("cache")], ..by_its_queue };
    assert_eq!(of_cache(by_its_queue.says().await), once);
    let by_everything = Case::new(definition).run_first("minutes");
    let by_everything = Case { pauses: vec![Pause::All, task("cache")], ..by_everything };
    assert_eq!(of_cache(by_everything.says().await), once);

    // On the first date `load` may have nothing to do, so its pause may still hold the next one.
    let unsure = Case::new(files).done("minutes", all_dates()).done("load", [FIRST]);
    let said = of_cache(Case { pauses: vec![task("cache")], ..unsure }.says().await);
    assert!(said[0].starts_with("cache may be held on 2 of 4 dates: "), "{said:?}");
    assert_eq!(said[1..], ["cache would run on 2 of 4 dates."]);
}

/// The ways out of `load` being blocked on `minutes`, which another chain makes.
#[tokio::test]
async fn a_blocked_task_can_have_its_need_run_first_go_without_it_or_be_left_out() {
    let definition = || {
        files().pipeline("minutes", |p| {
            p.task(report).after(archive).needs(minutes.done_on_same_date());
        })
    };
    assert_eq!(
        Case::new(definition).done("minutes", [FIRST]).run_first("minutes").says().await,
        [
            "minutes would be skipped on 1 of 4 dates: it has succeeded already.",
            "minutes would run first on 3 of 4 dates.",
            "load would run on all 4 dates.",
            "cache would run on all 4 dates.",
            "series would be skipped on 3 of 4 dates: too late, as its latest start has passed (next_morning).",
            "series would run on 1 of 4 dates.",
            "report would run on all 4 dates.",
        ],
        "a task before the date's chain meets its waits and needs"
    );
    assert_eq!(
        Case::new(files).ignore_conditions_of("load").ignore_conditions_of("series").says().await,
        [
            "load would run on all 4 dates, checking none of its conditions.",
            "cache would run on all 4 dates.",
            "series would run on all 4 dates, checking none of its conditions.",
        ],
        "each only for the tasks named"
    );
    assert_eq!(
        Case::new(files).leave_out("load").says().await,
        [
            "load would be left out on all 4 dates.",
            "cache would not be reached on all 4 dates: follows load.",
            "series would not be reached on all 4 dates: follows load.",
        ],
        "with what only it leads to"
    );
}

#[test]
fn a_choice_the_backfill_cannot_follow_is_refused() {
    let definition = files().pipeline("others", |p| {
        p.task(report);
        p.task(newest).latest_date_only();
        p.task(other).off_if(true, "not here");
    });
    let registry = Registry::build(definition).unwrap();
    let refused = |task: &str, choices: Choices| choices.refuse(&registry, registry.task(task).unwrap());
    let named = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    let first = |names: &[&str]| Choices { run_first: named(names), ..Choices::default() };
    let without = |names: &[&str]| Choices { leave_out: named(names), ..Choices::default() };
    assert_eq!(refused("archive", Choices { leave_out: named(&["load"]), ..first(&["minutes"]) }), Ok(()));
    for (task, choices, why) in [
        ("archive", first(&["nowhere"]), "there is no task named nowhere"),
        ("archive", first(&["minutes", "minutes"]), "minutes is named twice in `run_first`"),
        ("archive", first(&["other"]), "other is off in this deployment: not here"),
        ("archive", first(&["newest"]), "newest runs for its latest date only, so it cannot run first"),
        (
            "archive",
            first(&["report"]),
            "report takes an input and has no schedule to take it from, so it cannot run first",
        ),
        ("archive", first(&["load"]), "load follows archive already, so it cannot run first"),
        ("load", first(&["archive"]), "load follows archive: start the backfill from archive instead"),
        ("archive", without(&["minutes"]), "minutes is not a task this backfill would run"),
        ("archive", without(&["archive"]), "the backfill starts archive itself, so it cannot leave it out"),
        (
            "archive",
            Choices { ignore_conditions_of: named(&["load"]), ..without(&["load"]) },
            "load cannot both be left out and run without its conditions",
        ),
    ] {
        assert_eq!(refused(task, choices), Err(why.to_owned()));
    }
}

#[test]
fn a_long_range_is_looked_at_in_part_and_says_what_may_be_forgotten() {
    let registry = Registry::build(files()).unwrap();
    let choices = Choices::default();
    let route = Route::of_backfill(&registry, registry.task("archive").unwrap(), Value::Null, &choices);
    let (from, now) = (date(2025, 1, 1), "2026-12-04T12:00:00Z".parse().unwrap());
    let say = |to| {
        let dates: Vec<Date> = crate::dates::days_through(from, to).collect();
        would_backfill(
            "archive",
            (from, to),
            &plan(&registry, &route, &dates, &Facts::default(), now).unwrap(),
            false,
            &registry.zone,
        )
    };
    let said = say(date(2026, 6, 30));
    assert_eq!(said[1], "What follows is for the first 366 dates.");
    assert!(said[2].starts_with("load would be blocked on all 366 dates:"), "{said:?}");
    assert_eq!(
        said.last().unwrap(),
        "Runs are kept for 30d, so a success before 2026-11-04 may no longer be on record."
    );
    let one = say(from);
    assert_eq!(
        one[0],
        "Would run archive for its one date from 2025-01-01 to 2025-01-01, one date at a time, oldest first."
    );
    assert_eq!(say(date(2024, 12, 31)), ["Would run nothing: archive has no date from 2025-01-01 to 2024-12-31."]);
}
