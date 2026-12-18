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

#[expect(deprecated, reason = "naming the deprecated task in its pipeline warns")]
fn every_task(pipeline: &mut Pipeline) {
    pipeline.task(double);
    pipeline.task(old_double);
    pipeline.task(expect_attributes::expects_lints);
}

#[deny(unfulfilled_lint_expectations, dead_code, unused_variables)]
mod expect_attributes {
    use downbeat::prelude::*;

    #[task]
    #[expect(unused_variables, reason = "expect stays on the function, not on the empty handle struct")]
    #[expect(
        dead_code,
        reason = "macro default #[allow(dead_code)] is prepended so user #[expect(dead_code)] still fires"
    )]
    pub(super) async fn expects_lints(_run: Run, value: u32) -> TaskResult<u32> {
        fn unused_helper() {}
        let unused = value;
        Ok(value)
    }
}

#[tokio::test]
async fn expect_attributes_stay_on_the_function_after_default_allows() {
    let outcome = expect_attributes::expects_lints.test(&TestRun::new(expect_attributes::expects_lints), 5).await;
    assert_eq!(outcome, Outcome::Succeeded(5));
}

/// A raw identifier names a task by the word itself, as a person types it in the console and on
/// the command line.
#[task]
async fn r#match(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[test]
fn a_raw_function_name_names_the_task_without_its_prefix() {
    assert_eq!(<r#match as Task>::NAME, "match");
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("all", |pipeline| {
        pipeline.task(r#match).schedule(daily_at(time!("09:00")));
    });
    let checked = downbeat::testing::check(definition).unwrap();
    assert!(checked.pipelines.contains("  match\n"), "{}", checked.pipelines);
}

/// What `check` prints for a definition that names every task here.
fn check_output_of_every_task() -> String {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("all", every_task);
    definition = definition.pipeline("deadlines", deadline_tasks);
    downbeat::testing::check(definition).unwrap().pipelines
}

/// A date's runs start by its noon, UTC.
fn by_noon(date: Date) -> Timestamp {
    downbeat::time::at(date, time!("12:00"), "UTC")
}

/// A closed market has no dates.
fn open_markets(_date: Date, market: &String) -> bool {
    market != "closed"
}

/// A market's dates are ready from their first hour, UTC.
fn from_one_am(date: Date) -> civil::DateTime {
    date.to_datetime(time!("01:00"))
}

/// A market's runs start by noon, UTC; a market named `any` has no latest start.
fn market_noon(date: Date, market: &String) -> Option<Timestamp> {
    (market != "any").then(|| by_noon(date))
}

#[task]
async fn dated_by_noon(_run: Run, date: ForDate) -> TaskResult<Date> {
    Ok(*date)
}

#[task]
async fn market_by_noon(_run: Run, market: String) -> TaskResult<String> {
    Ok(market)
}

#[task]
async fn undated_by_noon(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn deadline_tasks(pipeline: &mut Pipeline) {
    pipeline.task(dated_by_noon).start_by(by_noon);
    pipeline.task(market_by_noon).dates(open_markets).not_before(from_one_am).start_by(market_noon);
    pipeline.task(undated_by_noon).start_by(by_noon);
}

#[test]
fn check_names_a_task_s_dates_rule_and_time_functions_in_either_shape() {
    let output = check_output_of_every_task();
    assert!(
        output.contains("  dated_by_noon\n    started only by people and programs\n    start by by_noon\n"),
        "{output}"
    );
    let market = "  market_by_noon\n    started only by people and programs\n    for dates by open_markets\n    not before from_one_am\n    start by market_noon\n";
    assert!(output.contains(market), "{output}");
    assert!(
        output.contains("  undated_by_noon\n    started only by people and programs\n    start by by_noon\n"),
        "{output}"
    );
}
