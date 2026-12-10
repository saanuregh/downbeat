//! A task's `.test(…)` holds its values to the checks production applies: the input and output go
//! through JSON and the stored value limit, a program step's arguments are checked as a run checks
//! them, and a test run's program steps end as `TestRun::program_ending` says.

use downbeat::MAX_VALUE_BYTES;
use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Reading {
    value: f64,
}

/// JSON has no NaN: serde writes it as `null`, which does not decode back into an `f64`.
#[task]
async fn reads_nan(_run: Run) -> TaskResult<Reading> {
    Ok(Reading { value: f64::NAN })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Tagged {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

/// An empty list is left out of the JSON, and without `#[serde(default)]` it cannot be read back.
#[task]
async fn tags_nothing(_run: Run) -> TaskResult<Tagged> {
    Ok(Tagged { tags: Vec::new() })
}

#[task]
async fn tags_one(_run: Run) -> TaskResult<Tagged> {
    Ok(Tagged { tags: vec!["daily".into()] })
}

#[task]
async fn writes_too_much(_run: Run) -> TaskResult<String> {
    Ok("x".repeat(MAX_VALUE_BYTES))
}

/// Runs one program step given its input as an argument.
#[task]
async fn searches(run: Run, pattern: String) -> TaskResult<()> {
    run.run_program(Program::new("grep").arg(pattern)).await
}

/// Runs one program step.
#[task]
async fn counts_rows(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("wc")).await
}

/// Runs one program step given a line on standard input, then one given none.
#[task]
async fn feeds_rows(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("wc").stdin("one row")).await?;
    run.run_program(Program::new("wc")).await
}

/// Gives its program step standard input twice.
#[task]
async fn feeds_rows_twice(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("wc").stdin("one row").stdin("another row")).await
}

#[tokio::test]
async fn an_output_that_does_not_round_trip_through_json_fails() {
    let Outcome::Failed(error) = reads_nan.test(&TestRun::new(reads_nan)).await else { panic!("NaN is not JSON") };
    assert!(error.contains("does not decode"), "{error}");

    let Outcome::Failed(error) = tags_nothing.test(&TestRun::new(tags_nothing)).await else {
        panic!("the field is missing")
    };
    assert!(error.contains("missing field `tags`"), "{error}");
    let tagged = tags_one.test(&TestRun::new(tags_one)).await;
    assert_eq!(tagged, Outcome::Succeeded(Tagged { tags: vec!["daily".into()] }));
}

#[tokio::test]
async fn an_output_over_the_limit_fails() {
    let Outcome::Failed(error) = writes_too_much.test(&TestRun::new(writes_too_much)).await else {
        panic!("too large")
    };
    assert!(error.contains("the limit is 64 KiB"), "{error}");
}

#[tokio::test]
async fn a_program_step_refuses_a_value_that_looks_like_an_option() {
    let run = TestRun::new(searches).program_ending(Outcome::Succeeded(()));
    let Outcome::Failed(error) = searches.test(&run, "-v".into()).await else { panic!("refused") };
    assert!(error.contains("looks like an option"), "{error}");
    assert!(run.programs().is_empty(), "a refused program is not started, so not recorded");
    assert_eq!(searches.test(&run, "error".into()).await, Outcome::Succeeded(()));
    assert_eq!(run.programs()[0].args(), ["error"]);
}

#[tokio::test]
async fn a_program_step_ends_as_the_test_says() {
    let run = TestRun::new(counts_rows).program_ending(Outcome::Succeeded(()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Succeeded(()));

    let run = TestRun::new(counts_rows).program_ending(Outcome::NotReady("the file is not there".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::NotReady("the file is not there".into()));

    let run = TestRun::new(counts_rows).program_ending(Outcome::Skipped("nothing new".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Skipped("nothing new".into()));

    let run = TestRun::new(counts_rows).program_ending(Outcome::Failed("wc exited with status 1".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Failed("wc exited with status 1".into()));

    // A step the run's stop ended asks the run to stop, so the error it returns is the stop's.
    let run = TestRun::new(counts_rows).program_ending(Outcome::Stopped("wc was stopped".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Stopped("wc was stopped".into()));
}

#[tokio::test]
async fn a_test_run_records_a_steps_standard_input_and_refuses_it_given_twice() {
    let run = TestRun::new(feeds_rows).program_ending(Outcome::Succeeded(())).program_ending(Outcome::Succeeded(()));
    assert_eq!(feeds_rows.test(&run).await, Outcome::Succeeded(()));
    let given: Vec<String> = run.programs().iter().map(|program| program.stdin().to_owned()).collect();
    assert_eq!(given, ["one row", ""]);

    let run = TestRun::new(feeds_rows_twice).program_ending(Outcome::Succeeded(()));
    assert_eq!(
        feeds_rows_twice.test(&run).await,
        Outcome::Failed(".stdin(…) is given twice, and the second would replace the first; keep one".into())
    );
    assert!(run.programs().is_empty(), "a refused program is not started, so not recorded");
}

#[tokio::test]
async fn a_cancelled_run_does_not_start_its_program_step() {
    let run = TestRun::new(counts_rows).already_asked_to_stop().program_ending(Outcome::Succeeded(()));
    let Outcome::Stopped(error) = counts_rows.test(&run).await else { panic!("not started, and stopped") };
    assert!(error.contains("was not started"), "{error}");
    assert!(run.programs().is_empty(), "a program that was not started is not recorded");
}
