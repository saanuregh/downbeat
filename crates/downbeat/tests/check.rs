//! `check` rejects every kind of mistake the compiler cannot catch, naming the job and the fix.

use downbeat::prelude::*;

struct Calendar;
struct Pool;

#[job(if_changed)]
async fn first(_run: Run, _nothing: ()) -> JobResult<u32> {
    Ok(1)
}

#[job]
async fn second(_run: Run) -> JobResult<u32> {
    Ok(2)
}

#[job]
async fn needs_both(_run: Run, (a, b): (u32, u32)) -> JobResult<()> {
    let _ = (a, b);
    Ok(())
}

#[job]
async fn loop_a(_run: Run, n: u32) -> JobResult<u32> {
    Ok(n)
}

#[job]
async fn loop_b(_run: Run, n: u32) -> JobResult<u32> {
    Ok(n)
}

#[job]
async fn uses_pool(_run: Run, _pool: &Pool) -> JobResult<()> {
    Ok(())
}

#[job]
async fn waits_on_itself(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn forgotten(_run: Run) -> JobResult<()> {
    Ok(())
}

fn holidays(_date: NaiveDate, _calendar: &Calendar) -> Day {
    Day::Normal
}

fn open_days(_date: NaiveDate, _calendar: &Calendar) -> DateIs {
    DateIs::Open
}

fn broken(pipeline: &mut Pipeline) {
    pipeline.job(first).schedule(daily_at(["25:00"]));
    pipeline.job(second).schedule(every(1.hours()).in_environments(["prodution"]).day_rule(holidays));
    pipeline.job(needs_both).after((first, second));
    pipeline.job(loop_a).after(loop_b);
    pipeline.job(loop_b).after(loop_a);
    pipeline.job(uses_pool);
    pipeline.job(waits_on_itself).needs(waits_on_itself.done_within(1.hours()));
}

fn definition() -> Definition {
    let mut definition = Definition::new("");
    definition.environments(["production"]);
    definition.pipeline("broken", broken);
    definition
}

#[test]
fn check_names_each_problem_and_its_fix() {
    let problems = downbeat::testing::check_problems(definition()).unwrap_err();
    let problems = problems.lines();
    let expect = [
        "definition: no zone is set",
        "first: if_changed needs a job that takes an input",
        "first: '25:00' is not a time",
        "second: environment 'prodution' is not one the definition lists",
        "second: its day rule holidays takes &check::Calendar but the definition does not provide one",
        "needs_both: its parents can never end in the same chain",
        "loop_a: its links form a cycle",
        "uses_pool: it takes &check::Pool but the definition does not provide one; add definition.provide(…), or if it is the job's input, take it by value: `check::Pool`, not `&check::Pool`",
        "forgotten: no pipeline names this job",
        "waits_on_itself: a job cannot need itself",
    ];
    for expected in expect {
        assert!(problems.iter().any(|problem| problem.starts_with(expected)), "missing {expected:?} in {problems:#?}");
    }
}

#[test]
fn check_refuses_shutdown_timings_that_cannot_fit_in_the_stop_window() {
    let settings = downbeat::Settings {
        kill_grace: std::time::Duration::from_secs(25),
        stop_within: std::time::Duration::from_secs(30),
        ..downbeat::Settings::DEFAULT
    };
    let mut definition = Definition::new("UTC");
    definition.settings(settings);
    let problems = downbeat::testing::check_problems(definition).unwrap_err();
    let problems = problems.lines();
    assert!(
        problems.iter().any(|problem| problem.starts_with("settings:") && problem.contains("stop_within")),
        "{problems:#?}"
    );
}

#[job(dates = open_days)]
async fn undated(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn dated(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

#[job]
async fn dated_needs_undated(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

#[job]
async fn undated_needs_dated(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Dated, with every date open.
#[job(dates = open_days)]
async fn after_open_days(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn misdated(pipeline: &mut Pipeline) {
    pipeline.job(undated).schedule(daily_at(["07:00"]).for_previous_date());
    pipeline.job(dated).schedule(daily_at(["07:00"]).for_previous_date().only_after_job_dates());
    pipeline.job(after_open_days).schedule(daily_at(["07:00"]).only_after_job_dates());
    pipeline.job(dated_needs_undated).needs(undated.done_on_same_date());
    pipeline.job(undated_needs_dated).needs(dated.done_on_same_date());
}

#[test]
fn check_names_each_misuse_of_dates() {
    let mut definition = Definition::new("UTC");
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("misdated", misdated);
    let problems = downbeat::testing::check_problems(definition).unwrap_err();
    let problems = problems.lines();
    let expect = [
        "undated: its schedule undated has .for_previous_date(), which needs a dated job: give its function a `date: ForDate` parameter",
        "dated_needs_undated: done_on_same_date() needs both jobs dated, and undated is not",
        "undated_needs_dated: done_on_same_date() needs both jobs dated, and undated_needs_dated is not",
        "dated: its schedule dated has .only_after_job_dates(), but the job has no dates rule of its own or its parents', so every day is one of its dates: give it a dates rule, or remove the option",
        "after_open_days: its schedule after_open_days has .only_after_job_dates(), which needs .for_previous_date(): add it, so each run is for the day before",
    ];
    for expected in expect {
        assert!(problems.contains(&expected.to_owned()), "missing {expected:?} in {problems:#?}");
    }
    assert!(
        !problems.iter().any(|problem| problem.starts_with("undated:") && problem.contains("dates")),
        "an undated job may have dates: {problems:#?}"
    );
}
