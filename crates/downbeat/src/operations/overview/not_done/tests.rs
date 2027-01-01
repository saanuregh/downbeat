use super::*;
use crate::Definition;
use crate::pipeline::TaskFacts as _;
use crate::rpc::types::SkippedBecause;

stub_tasks! {
    prices: () => (), candles: () => (), report: () => (), alone: () => (), other: () => (), third: () => (),
    off: () => (),
}

/// `prices`, then `candles`, then `report`; `other` waits for `prices`; `alone` and `third` stand alone.
fn registry() -> Registry {
    let definition = Definition::new("UTC").pipeline("p", |p| {
        p.task(prices);
        p.task(candles).after(prices);
        p.task(report).after(candles);
        p.task(other).waits_for(prices.done_on_same_date());
        p.task(alone);
        p.task(third);
        p.task(off).off_if(true, "not here");
    });
    Registry::build(definition).unwrap()
}

/// The same, where `prices` makes something for each date.
fn dated() -> Registry {
    let mut registry = registry();
    registry.tasks.get_mut("prices").unwrap().spec.reads_date = true;
    registry
}

fn day(day: i8) -> Date {
    jiff::civil::date(2030, 1, day)
}

/// 12:00 UTC on that day of January 2030, some minutes later.
fn at(on: i8, minutes: i64) -> Timestamp {
    day(on).at(12, 0, 0, 0).in_tz("UTC").unwrap().timestamp() + SignedDuration::from_mins(minutes)
}

const NOW_DAY: i8 = 10;

fn run(task: &str, on: i8, status: RunStatus) -> LatestOnDay {
    LatestOnDay {
        task_name: task.to_owned(),
        for_date: day(on),
        run_id: Uuid::from_u128(on.unsigned_abs().into()),
        status,
        skipped_because: None,
        finished_at: at(on, 0),
        reason: Some(format!("{status}.")),
        actor: None,
        done_at: (status == RunStatus::Succeeded).then(|| at(on, 0)),
        is_retry: false,
    }
}

fn skipped(task: &str, on: i8, because: SkippedBecause) -> LatestOnDay {
    LatestOnDay { skipped_because: Some(because), ..run(task, on, RunStatus::Skipped) }
}

fn failed_at(task: &str, minutes: i64, reason: &str) -> LatestOnDay {
    LatestOnDay {
        finished_at: at(NOW_DAY, minutes),
        reason: Some(reason.to_owned()),
        ..run(task, NOW_DAY, RunStatus::Failed)
    }
}

fn under_way(task: &str, on: i8, status: RunStatus) -> UnfinishedOnDay {
    UnfinishedOnDay {
        task_name: task.to_owned(),
        for_date: day(on),
        run_id: Uuid::nil(),
        status,
        actor: None,
        progress: None,
        created_at: at(NOW_DAY, 0),
        started_at: None,
        in_backfill: false,
    }
}

fn missed(task: &'static str, on: i8, minutes: i64) -> Missed {
    Missed { task, schedule: task.to_owned(), for_date: day(on), due_at: at(on, minutes), once_a_day: false }
}

fn put_right(task: &str, on: i8, was: Option<(Timestamp, &str)>, marked: bool) -> PutRight {
    PutRight {
        task_name: task.to_owned(),
        for_date: day(on),
        run_id: Uuid::nil(),
        by: "asha@example.com".to_owned(),
        marked,
        at: at(NOW_DAY, 5),
        started_at: None,
        was_at: was.map(|(at, _)| at),
        was_reason: was.map(|(_, reason)| reason.to_owned()),
    }
}

fn of(latest: impl IntoIterator<Item = LatestOnDay>) -> Facts {
    Facts { latest: latest.into_iter().collect(), ..Facts::default() }
}

fn judged(registry: &Registry, facts: &Facts) -> Vec<NotDone> {
    judge(registry, facts, at(NOW_DAY, 0))
}

/// Each listed task with its kind and the days of January it misses.
fn listed(registry: &Registry, facts: &Facts) -> Vec<(&'static str, Kind, Vec<i8>)> {
    judged(registry, facts)
        .into_iter()
        .map(|task| (task.task, task.kind, task.days.iter().map(|date| date.day()).collect()))
        .collect()
}

#[test]
fn a_day_is_done_or_not_by_its_latest_run() {
    use RunStatus::{Cancelled, Expired, Failed, Succeeded};
    let registry = registry();
    let one = |latest| listed(&registry, &of([latest]));

    assert!(one(run("alone", 9, Succeeded)).is_empty(), "succeeded");
    assert_eq!(one(run("alone", 9, Failed)), [("alone", Kind::Failed, vec![9])]);
    assert_eq!(one(run("alone", 9, Expired)), [("alone", Kind::Expired, vec![9])]);
    assert_eq!(one(run("alone", 9, Cancelled)), [("alone", Kind::Cancelled, vec![9])]);
    assert_eq!(one(skipped("alone", 9, SkippedBecause::NeedNotMet)), [("alone", Kind::Skipped, vec![9])]);
    assert!(one(skipped("alone", 9, SkippedBecause::DateOff)).is_empty(), "there was nothing to do");
    assert!(
        one(LatestOnDay { done_at: Some(at(9, 5)), ..run("alone", 9, Failed) }).is_empty(),
        "marked as succeeded since"
    );
    assert_eq!(one(run("off", 9, Failed)), [("off", Kind::Failed, vec![9])], "whoever asks for one that is off");
    assert!(one(run("gone", 9, Failed)).is_empty(), "nor has one the definition dropped");
}

#[test]
fn a_later_day_settles_an_earlier_one_only_when_the_newest_is_all_that_matters() {
    let latest = |task| [run(task, 7, RunStatus::Failed), run(task, 8, RunStatus::Succeeded)];

    assert!(listed(&registry(), &of(latest("prices"))).is_empty(), "no task of the chain takes the date");
    let dated = dated();
    for task in ["prices", "candles", "report"] {
        let found = judged(&dated, &of(latest(task)));
        assert_eq!(found.len(), 1, "{task}: the 7th is still missing");
        assert!(!found[0].one_run_settles);
    }
    assert!(listed(&dated, &of(latest("alone"))).is_empty(), "it is in no chain with a dated task");

    let skip_later = skipped("alone", 8, SkippedBecause::DateOff);
    let with = |later| listed(&registry(), &of([run("alone", 7, RunStatus::Failed), later]));
    assert_eq!(with(skip_later.clone()), [("alone", Kind::Failed, vec![7])], "a skip did no work");
    let after_a_success = LatestOnDay { done_at: Some(at(8, -60)), ..skip_later };
    assert!(with(after_a_success).is_empty(), "the work was done before a run found nothing to do");
}

#[test]
fn days_are_listed_oldest_first_with_what_settles_them() {
    let failing = |task| [9, 7, 8].map(|on| run(task, on, RunStatus::Failed));
    let found = judged(&registry(), &of(failing("alone")));
    assert_eq!(found[0].days, [day(7), day(8), day(9)]);
    assert!(found[0].one_run_settles, "one run for the 9th is enough");
    assert_eq!(found[0].last_try.as_ref().unwrap().ended_at, at(9, 0), "a retry is of the newest");

    assert!(!judged(&dated(), &of(failing("prices")))[0].one_run_settles, "each day needs its own run");
    assert!(!judged(&registry(), &of([run("alone", 9, RunStatus::Failed)]))[0].one_run_settles, "there is only one");
}

#[test]
fn a_cancelled_day_is_not_listed_beside_one_that_went_wrong() {
    let facts = of([run("alone", 8, RunStatus::Failed), run("alone", 9, RunStatus::Cancelled)]);
    assert_eq!(listed(&registry(), &facts), [("alone", Kind::Failed, vec![8])]);
    assert!(!Kind::Cancelled.counts() && !Kind::PutRight.counts() && Kind::Failed.counts());

    let cancelled = || of([run("alone", 9, RunStatus::Cancelled)]);
    let overdue = Facts { overdue: HashMap::from([("alone", None)]), ..cancelled() };
    assert_eq!(listed(&registry(), &overdue), [("alone", Kind::Overdue, vec![])], "it is overdue all the same");
    let was = Some((at(10, -30), "Failed: no."));
    let right = Facts { put_right: vec![put_right("alone", 10, was, false)], ..cancelled() };
    assert_eq!(listed(&registry(), &right), [("alone", Kind::PutRight, vec![])]);
}

#[test]
fn a_start_no_server_made_is_listed_until_a_run_for_its_day_did_the_work() {
    let registry = registry();
    let with =
        |latest: Vec<LatestOnDay>| listed(&registry, &Facts { missed: vec![missed("alone", 9, 30)], ..of(latest) });
    let ended = |on, minutes, status| LatestOnDay { finished_at: at(on, minutes), ..run("alone", on, status) };

    assert_eq!(with(vec![]), [("alone", Kind::DidNotStart, vec![9])], "no run at all");
    assert!(with(vec![ended(9, 40, RunStatus::Succeeded)]).is_empty(), "a later run did it");
    assert_eq!(
        with(vec![ended(9, 10, RunStatus::Succeeded)]),
        [("alone", Kind::DidNotStart, vec![9])],
        "the run before it did its own work, not this one's"
    );
    assert_eq!(with(vec![ended(9, 40, RunStatus::Failed)]), [("alone", Kind::Failed, vec![9])], "a run can be retried");
    assert!(with(vec![ended(10, 0, RunStatus::Succeeded)]).is_empty(), "only the newest day matters");
    let marked = LatestOnDay { done_at: Some(at(9, 45)), ..ended(9, 10, RunStatus::Succeeded) };
    assert!(with(vec![marked]).is_empty(), "a person marked it as done since");
    let once = Missed { once_a_day: true, ..missed("alone", 9, 30) };
    let facts = Facts { missed: vec![once], ..of([ended(9, 10, RunStatus::Succeeded)]) };
    assert!(listed(&registry, &facts).is_empty(), "the schedule would have started nothing");
    let later = Facts { missed: vec![missed("prices", 9, 30)], ..of([run("prices", 10, RunStatus::Succeeded)]) };
    assert_eq!(listed(&dated(), &later), [("prices", Kind::DidNotStart, vec![9])], "each day matters");

    let nothing_to_do = |on| LatestOnDay { finished_at: at(on, 40), ..skipped("alone", on, SkippedBecause::DateOff) };
    assert!(with(vec![nothing_to_do(9)]).is_empty(), "there was nothing to do that day");
    assert_eq!(with(vec![nothing_to_do(10)]), [("alone", Kind::DidNotStart, vec![9])], "a later skip did no work");
    assert_eq!(
        with(vec![ended(9, 10, RunStatus::Cancelled)]),
        [("alone", Kind::DidNotStart, vec![9])],
        "a person cancelled the run before it"
    );
    assert_eq!(with(vec![ended(9, 40, RunStatus::Cancelled)]), [("alone", Kind::Cancelled, vec![9])]);
}

#[test]
fn a_run_under_way_belongs_to_its_tasks_row() {
    let registry = registry();
    let found = |runs: Vec<UnfinishedOnDay>, registry: &Registry| {
        let facts = Facts { unfinished: runs, ..of([run("prices", 8, RunStatus::Failed)]) };
        judged(registry, &facts).remove(0).under_way.map(|run| (run.for_date.day(), run.status))
    };
    assert_eq!(found(vec![], &registry), None);
    assert_eq!(found(vec![under_way("alone", 8, RunStatus::Running)], &registry), None, "another task's");
    assert_eq!(found(vec![under_way("prices", 8, RunStatus::Queued)], &registry), Some((8, RunStatus::Queued)));
    // As they are read: those that run first.
    let both = vec![under_way("prices", 9, RunStatus::Running), under_way("prices", 8, RunStatus::Queued)];
    assert_eq!(found(both.clone(), &registry), Some((9, RunStatus::Running)), "a later day settles it too");
    assert_eq!(found(both, &dated()), Some((8, RunStatus::Queued)), "unless each day needs its own run");
    let backfilled = UnfinishedOnDay { in_backfill: true, ..under_way("prices", 8, RunStatus::Running) };
    assert_eq!(
        found(vec![backfilled], &registry),
        Some((8, RunStatus::Running)),
        "a backfill does the missing day too"
    );
}

#[test]
fn a_blocked_schedule_comes_before_what_it_left_and_overdue_after() {
    let registry = registry();
    let blocked = HashMap::from([("alone", (at(9, 0), "no calendar".to_owned()))]);
    let facts = Facts { blocked, ..of([run("alone", 9, RunStatus::Failed)]) };
    assert_eq!(listed(&registry, &facts), [("alone", Kind::CannotStart, vec![9])]);

    let overdue = || HashMap::from([("alone", Some(at(9, 0)))]);
    let facts = Facts { overdue: overdue(), ..Facts::default() };
    assert_eq!(listed(&registry, &facts), [("alone", Kind::Overdue, vec![])]);
    let by_hand = under_way("alone", 10, RunStatus::Queued);
    let backfilled = UnfinishedOnDay { in_backfill: true, ..under_way("alone", 10, RunStatus::Running) };
    let held_up = [
        Facts { overdue: overdue(), ..Facts::default() },
        Facts { blocked: HashMap::from([("alone", (at(9, 0), "no calendar".to_owned()))]), ..Facts::default() },
    ];
    for facts in held_up {
        let facts = Facts { unfinished: vec![backfilled.clone()], ..facts };
        assert!(judged(&registry, &facts)[0].under_way.is_none(), "a backfill does not help it");
        let facts = Facts { unfinished: vec![backfilled.clone(), by_hand.clone()], ..facts };
        let found = judged(&registry, &facts)[0].under_way.as_ref().map(|run| run.status);
        assert_eq!(found, Some(RunStatus::Queued), "a person started it");
    }
    let facts = Facts { overdue: overdue(), ..of([run("alone", 9, RunStatus::Failed)]) };
    assert_eq!(listed(&registry, &facts), [("alone", Kind::Failed, vec![9])], "the failure says more");
}

#[test]
fn what_a_person_put_right_stays_listed_if_it_was_not_done() {
    let registry = registry();
    let kinds = |done: PutRight, missed: Vec<Missed>| {
        let facts = Facts { put_right: vec![done], missed, ..of([run("alone", 10, RunStatus::Succeeded)]) };
        listed(&registry, &facts).into_iter().map(|(_, kind, _)| kind).collect::<Vec<_>>()
    };
    let was = Some((at(10, -30), "Failed: no."));
    assert_eq!(kinds(put_right("alone", 10, was, false), vec![]), [Kind::PutRight], "a retry that worked");
    assert_eq!(kinds(put_right("alone", 10, None, true), vec![]), [Kind::PutRight], "marked as succeeded");
    assert_eq!(kinds(put_right("alone", 10, None, false), vec![missed("alone", 10, -60)]), [Kind::PutRight]);
    assert!(kinds(put_right("alone", 10, None, false), vec![]).is_empty(), "a start by hand put nothing right");

    let still = Facts {
        put_right: vec![put_right("alone", 9, was, false)],
        ..of([run("alone", 9, RunStatus::Succeeded), run("alone", 10, RunStatus::Failed)])
    };
    assert_eq!(listed(&registry, &still), [("alone", Kind::Failed, vec![10])], "it failed again since");
}

#[test]
fn a_retry_that_failed_names_who_retried() {
    let retried = LatestOnDay {
        actor: Some("asha@example.com".to_owned()),
        is_retry: true,
        ..run("alone", 9, RunStatus::Failed)
    };
    let by = |latest| judged(&registry(), &of([latest]))[0].last_try.clone().unwrap().retried_by;
    assert_eq!(by(retried.clone()).as_deref(), Some("asha@example.com"));
    assert_eq!(by(LatestOnDay { is_retry: false, ..retried }), None, "a start by hand is no retry");
}

#[test]
fn the_one_to_look_at_first_is_on_top() {
    let names = |registry: &Registry, facts: &Facts| -> Vec<&str> {
        judged(registry, facts).iter().map(|task| task.task).collect()
    };
    let registry = registry();
    let failed = |task| run(task, 10, RunStatus::Failed);
    assert_eq!(
        names(&registry, &of([failed("alone"), failed("candles"), failed("prices")])),
        ["prices", "candles", "alone"],
        "the more tasks wait for it, the higher"
    );
    let days = of([failed("alone"), failed("third"), run("third", 9, RunStatus::Failed)]);
    assert_eq!(names(&registry, &days), ["third", "alone"], "then the more days");
    let cancelled = of([run("prices", 10, RunStatus::Cancelled), failed("alone")]);
    assert_eq!(names(&registry, &cancelled), ["alone", "prices"], "what a person cancelled is last");

    let dated = dated();
    let again = of([run("prices", 7, RunStatus::Failed), run("prices", 10, RunStatus::Succeeded), failed("alone")]);
    assert_eq!(names(&dated, &again), ["alone", "prices"], "one that works again is less urgent");
    assert_eq!(judged(&registry, &of([failed("prices")]))[0].waiting, 3, "two follow it and one waits for it");
}

#[test]
fn a_deadline_still_ahead_comes_first() {
    fn by_one(date: Date) -> jiff::civil::DateTime {
        date.at(13, 0, 0, 0)
    }
    let definition = Definition::new("UTC").pipeline("p", |p| {
        p.task(prices);
        p.task(candles).after(prices);
        p.task(alone).start_by(by_one);
    });
    let registry = Registry::build(definition).unwrap();
    let facts = of([run("prices", 10, RunStatus::Failed), run("alone", 10, RunStatus::Failed)]);
    let first = |now| {
        let found = judge(&registry, &facts, now);
        (found[0].task, found[0].start_by)
    };
    assert_eq!(first(at(10, 0)), ("alone", Some(at(10, 60))));
    assert_eq!(first(at(10, 61)), ("prices", None), "a deadline that has passed puts nothing first");

    let right = Facts {
        put_right: vec![put_right("alone", 10, Some((at(10, -30), "Failed: no.")), false)],
        ..of([run("prices", 10, RunStatus::Failed), run("alone", 10, RunStatus::Succeeded)])
    };
    let found = judge(&registry, &right, at(10, 0));
    assert_eq!((found[0].task, found[1].kind, found[1].start_by), ("prices", Kind::PutRight, None), "it has met it");
}

/// The rows as the tasks they hold.
fn rows(facts: &Facts) -> Vec<Vec<&'static str>> {
    let mut rows: Vec<Vec<&'static str>> = together(judged(&registry(), facts))
        .iter()
        .map(|row| row.tasks().iter().map(|task| task.task).collect())
        .collect();
    for row in &mut rows {
        row.sort_unstable();
    }
    rows.sort_unstable();
    rows
}

#[test]
fn tasks_that_failed_together_with_the_same_reason_are_one_row() {
    let three = |last_at, last_reason| {
        rows(&of([failed_at("alone", 0, "no"), failed_at("other", 4, "no"), failed_at("third", last_at, last_reason)]))
    };
    let apart = [vec!["alone"], vec!["other"], vec!["third"]];
    assert_eq!(three(10, "no"), [vec!["alone", "other", "third"]], "ten minutes apart");
    assert_eq!(three(11, "no"), apart, "eleven minutes apart");
    assert_eq!(three(4, "No"), apart, "one word differs");
    assert_eq!(rows(&of([failed_at("alone", 0, "no"), failed_at("other", 0, "no")])), [["alone"], ["other"]], "two");
}

#[test]
fn one_that_a_person_put_right_stays_in_its_row() {
    let facts = Facts {
        put_right: vec![put_right("third", NOW_DAY, Some((at(NOW_DAY, 2), "no")), false)],
        ..of([failed_at("alone", 0, "no"), failed_at("other", 4, "no"), run("third", NOW_DAY, RunStatus::Succeeded)])
    };
    assert_eq!(rows(&facts), [vec!["alone", "other", "third"]]);
}

#[test]
fn tasks_that_no_server_started_are_one_row() {
    let missed = |tasks: &[&'static str]| {
        rows(&Facts { missed: tasks.iter().map(|task| missed(task, 9, 0)).collect(), ..Facts::default() })
    };
    assert_eq!(missed(&["alone", "other", "third"]), [vec!["alone", "other", "third"]]);
    assert_eq!(missed(&["alone", "third"]), [["alone"], ["third"]]);
}

#[test]
fn what_may_be_listed_misses_a_day_or_is_held_up() {
    let facts = of([
        run("alone", 9, RunStatus::Failed),
        run("third", 7, RunStatus::Failed),
        run("other", 8, RunStatus::Succeeded),
    ]);
    assert_eq!(may_be_listed(&registry(), &facts), ["alone", "third"]);
    let overdue = Facts { overdue: HashMap::from([("other", None)]), ..Facts::default() };
    assert_eq!(may_be_listed(&registry(), &overdue), ["other"]);
}
