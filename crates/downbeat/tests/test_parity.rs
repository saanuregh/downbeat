//! A job's `.test(…)` holds its values to the checks production applies: the input and output go
//! through JSON and the stored value limit, a program job's arguments are checked as the worker
//! checks them, and a test run's program steps end as `TestRun::program_output` says.

use downbeat::MAX_VALUE_BYTES;
use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Reading {
    value: f64,
}

/// JSON has no NaN: serde writes it as `null`, which does not decode back into an `f64`.
#[job]
async fn reads_nan(_run: Run) -> JobResult<Reading> {
    Ok(Reading { value: f64::NAN })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Tagged {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

/// An empty list is left out of the JSON, and without `#[serde(default)]` it cannot be read back.
#[job]
async fn tags_nothing(_run: Run) -> JobResult<Tagged> {
    Ok(Tagged { tags: Vec::new() })
}

#[job]
async fn tags_one(_run: Run) -> JobResult<Tagged> {
    Ok(Tagged { tags: vec!["daily".into()] })
}

#[job]
async fn writes_too_much(_run: Run) -> JobResult<String> {
    Ok("x".repeat(MAX_VALUE_BYTES))
}

#[program]
fn searches(pattern: String) -> Program<()> {
    Program::new("grep").arg(pattern)
}

/// Runs one program step and returns its output.
#[job]
async fn counts_rows(run: Run) -> JobResult<u32> {
    run.run_program(Program::<u32>::new("wc")).await
}

#[tokio::test]
async fn an_output_that_does_not_round_trip_through_json_fails() {
    let Outcome::Failed(error) = reads_nan.test(&TestRun::new()).await else { panic!("NaN is not JSON") };
    assert!(error.contains("does not decode"), "{error}");

    let Outcome::Failed(error) = tags_nothing.test(&TestRun::new()).await else { panic!("the field is missing") };
    assert!(error.contains("missing field `tags`"), "{error}");
    let tagged = tags_one.test(&TestRun::new()).await;
    assert_eq!(tagged, Outcome::Succeeded(Tagged { tags: vec!["daily".into()] }));
}

#[tokio::test]
async fn an_output_over_the_limit_fails() {
    let Outcome::Failed(error) = writes_too_much.test(&TestRun::new()).await else { panic!("too large") };
    assert!(error.contains("the limit is 64 KiB"), "{error}");
}

#[test]
fn a_program_job_refuses_a_value_that_looks_like_an_option() {
    let Outcome::Failed(error) = searches.test(&TestRun::new(), "-v".into()) else { panic!("refused") };
    assert!(error.contains("looks like an option"), "{error}");
    let Outcome::Succeeded(spec) = searches.test(&TestRun::new(), "error".into()) else { panic!("accepted") };
    assert_eq!(spec.args(), ["error"]);
}

#[tokio::test]
async fn a_program_step_ends_as_the_test_says() {
    let run = TestRun::new().program_output(Outcome::<u32>::NotReady("the file is not there".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::NotReady("the file is not there".into()));

    let run = TestRun::new().program_output(Outcome::<u32>::Skipped("nothing new".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Skipped("nothing new".into()));

    let run = TestRun::new().program_output(Outcome::<u32>::Failed("wc exited with status 1".into()));
    assert_eq!(counts_rows.test(&run).await, Outcome::Failed("wc exited with status 1".into()));

    let run = TestRun::new().program_output(Outcome::Succeeded("x".repeat(MAX_VALUE_BYTES)));
    let Outcome::Failed(error) = counts_rows.test(&run).await else { panic!("too large") };
    assert!(error.contains("the limit is 64 KiB"), "{error}");
}

#[tokio::test]
async fn a_cancelled_run_does_not_start_its_program_step() {
    let run = TestRun::new().already_cancelled().program_output(Outcome::Succeeded(3_u32));
    let Outcome::Failed(error) = counts_rows.test(&run).await else { panic!("not started") };
    assert!(error.contains("was not started"), "{error}");
    assert!(run.programs().is_empty(), "a program that was not started is not recorded");
}
