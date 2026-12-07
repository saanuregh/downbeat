//! Attributes on a task function stay on the function, docs go on the handle, and `cfg` removes
//! every generated item.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

/// Doubles a number.
#[task]
#[inline]
#[must_use = "a task's result is its output"]
async fn double(_run: Run, value: u32) -> TaskResult<u32> {
    Ok(value * 2)
}

/// Replaced by `double`.
#[task]
#[deprecated = "use double"]
async fn old_double(_run: Run, value: u32) -> TaskResult<u32> {
    Ok(value * 2)
}

#[tokio::test]
#[expect(deprecated, reason = "the handle carries the deprecation, so naming it warns")]
async fn a_deprecated_task_warns_where_its_handle_is_used() {
    assert_eq!(old_double.test(&TestRun::new(old_double), 2).await, Outcome::Succeeded(4));
}

// `#[cfg]` after `#[task]`, so the macro sees it rather than the compiler removing the function first.
#[task]
#[cfg(any())]
async fn never_compiled(_run: Run) -> TaskResult<()> {
    compile_error!("a task behind a false cfg is removed with all its generated items")
}

#[tokio::test]
async fn attributes_stay_on_the_function() {
    let outcome = double.test(&TestRun::new(double), 21).await;
    assert_eq!(outcome, Outcome::Succeeded(42));
}

#[test]
fn a_disabled_task_is_not_registered() {
    let names: Vec<_> = downbeat::__private::inventory::iter::<downbeat::__private::CompiledTask>
        .into_iter()
        .map(|registered| registered.name)
        .collect();
    assert!(names.contains(&"double"));
    assert!(!names.contains(&"never_compiled"));
}

#[expect(deprecated, reason = "naming the deprecated task in its pipeline warns")]
fn every_task(pipeline: &mut Pipeline) {
    pipeline.task(double);
    pipeline.task(old_double);
}

/// What `check` prints for a definition that names every task here, as `check` requires.
fn check_output_of_every_task() -> String {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("all", every_task);
    definition.pipeline("deadlines", deadline_tasks);
    downbeat::testing::check(definition).unwrap().pipelines
}

/// A date's runs start by its noon, UTC.
fn by_noon(date: NaiveDate) -> DateIs {
    DateIs::open().until(date.and_time(chrono::NaiveTime::from_hms_opt(12, 0, 0).unwrap()).and_utc())
}

/// A market's dates are ready from their first hour and start by noon, UTC, and a closed market
/// has none.
fn market_hours(date: NaiveDate, market: &String) -> DateIs {
    let one = date.and_time(chrono::NaiveTime::from_hms_opt(1, 0, 0).unwrap()).and_utc();
    if market == "closed" { DateIs::off("closed") } else { by_noon(date).from(one) }
}

#[task(dates = by_noon)]
async fn dated_by_noon(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

#[task(dates = market_hours)]
async fn market_by_noon(_run: Run, market: String) -> TaskResult<String> {
    Ok(market)
}

#[task(dates = by_noon)]
async fn undated_by_noon(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn deadline_tasks(pipeline: &mut Pipeline) {
    pipeline.task(dated_by_noon);
    pipeline.task(market_by_noon);
    pipeline.task(undated_by_noon);
}

#[test]
fn check_names_a_task_s_dates_rule_in_either_shape() {
    let output = check_output_of_every_task();
    assert!(
        output.contains("  dated_by_noon\n    started only by people and programs\n    for dates by by_noon\n"),
        "{output}"
    );
    assert!(
        output.contains("  market_by_noon\n    started only by people and programs\n    on dates by market_hours\n"),
        "{output}"
    );
    assert!(
        output.contains("  undated_by_noon\n    started only by people and programs\n    on dates by by_noon\n"),
        "{output}"
    );
}
