//! The macros refuse a task whose signature the engine cannot call, at compile time, and
//! call one that takes `dry_run: DryRun` with its run's dry-run flag.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[test]
fn bad_task_signatures_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/compile_fail/*.rs");
}

/// Says what it would do, with its date, whether its run is dry and its input.
#[task]
async fn settle(_run: Run, date: ForDate, dry_run: DryRun, account: u32) -> TaskResult<String> {
    Ok(format!("{date} {account} dry={}", dry_run.is_on()))
}

/// Only a task that implements `SupportsDryRun` gets here.
fn supports_dry_runs<J: downbeat::SupportsDryRun>(task: J) -> J {
    task
}

#[tokio::test]
async fn a_task_takes_dry_run_after_its_date() {
    let day = downbeat::date!("2026-11-23");
    let dry = TestRun::new(supports_dry_runs(settle)).for_date(day).dry_run();
    assert_eq!(settle.test(&dry, 7).await, Outcome::Succeeded("2026-11-23 7 dry=true".into()));
    let real = TestRun::new(settle).for_date(day);
    assert_eq!(settle.test(&real, 7).await, Outcome::Succeeded("2026-11-23 7 dry=false".into()));

    let mut definition = Definition::new("Europe/London");
    definition = definition.pipeline("settlements", |pipeline: &mut Pipeline| {
        pipeline.task(settle).expect_success_every(26.hours());
    });
    let checked = downbeat::testing::check(definition).unwrap();
    assert!(
        checked.pipelines.contains("    expect success every 1d2h\n    supports dry run\n"),
        "check says a task that takes `DryRun` supports dry runs, after its limits:\n{}",
        checked.pipelines
    );
}

/// Tasks named as the macros' own variables once were. Each compiles beside a derived type.
#[allow(dead_code, reason = "compiling them is the test")]
mod plain_names {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
    pub(super) struct Lines {
        pub(super) lines: u32,
        #[task_data(not_compared)]
        note: String,
    }

    macro_rules! tasks_named {
        ($($name:ident),*) => {$(
            #[task]
            pub(super) async fn $name(_: Run, _: ForDate, _: DryRun, given: Lines, factor: &u32) -> TaskResult<u32> {
                Ok(given.lines * factor)
            }
        )*};
    }
    tasks_named!(run, input, output, state, value, choices, nested, body, date, dry_run, asked_to_stop);

    pub(super) fn lines(lines: u32) -> Lines {
        Lines { lines, note: String::new() }
    }
}

#[tokio::test]
async fn a_task_may_have_the_name_of_any_variable_of_the_macros() {
    let given = TestRun::new(plain_names::run).with_state(3);
    assert_eq!(plain_names::run.test(&given, plain_names::lines(2)).await, Outcome::Succeeded(6));
}
