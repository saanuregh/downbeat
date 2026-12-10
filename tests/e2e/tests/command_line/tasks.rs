//! `tasks`: the list of tasks, how to run one and what it does on a date, `day`, and the refusals
//! that point to `tasks` when `run-once` or `start` names a task the definition lacks or none at all.

use std::process::{Command, Stdio};

use crate::support;

/// The line `tasks` prints for `task`.
fn line_of<'a>(printed: &'a str, task: &str) -> &'a str {
    printed
        .lines()
        .find(|line| line.split_whitespace().next() == Some(task))
        .unwrap_or_else(|| panic!("no line for {task}: {printed}"))
}

/// The test product's exit code and standard error.
fn exit_and_error(args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (output.status.code(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn tasks_lists_every_task_by_pipeline_with_its_tags() {
    let (ok, printed) = support::e2e_app(&["tasks"]);
    assert!(ok, "{printed}");
    assert!(printed.lines().any(|line| line == "basics"), "pipelines head their tasks: {printed}");
    assert!(line_of(&printed, "echo").contains("[input Text]"), "{printed}");
    assert!(line_of(&printed, "says_if_dry").contains("dry run"), "{printed}");
    assert!(line_of(&printed, "backfilled_day").contains("reads date"), "{printed}");
    assert!(line_of(&printed, "switched_off").contains("off"), "{printed}");

    let market = line_of(&printed, "reads_a_market");
    assert!(market.contains("Reads one market's files."), "the doc's first sentence: {market}");
    assert!(!market.contains("Each market publishes"), "only the first sentence: {market}");
    assert!(printed.contains("Run `e2e-app tasks <name>` to see how to run one."), "{printed}");
}

#[test]
fn tasks_shows_a_tasks_input_fields_and_commands_to_paste() {
    let (ok, printed) = support::e2e_app(&["tasks", "reads_a_market"]);
    assert!(ok, "{printed}");
    assert!(printed.starts_with("reads_a_market, in pipeline runtime_rules\n"), "{printed}");
    assert!(printed.contains("Each market publishes at its own time."), "the whole doc: {printed}");
    assert!(printed.contains("Input: MarketDay, as JSON"), "{printed}");

    let field = |name: &str| line_of(&printed, name).to_owned();
    let market = field("market");
    assert!(market.contains("required") && market.contains(r#"one of "nse", "bse", "MCX""#), "{market}");
    assert!(market.contains("The market whose files to read."), "{market}");
    assert!(field("compare_with").contains("optional"), "{printed}");
    assert!(field("holidays_of").contains(r#"any of "nse", "bse", "MCX""#), "{printed}");
    assert!(
        printed.contains("Starts and conditions:\n  started only by people and programs\n"),
        "what starts it, as check says it: {printed}"
    );

    let input = r#"--input '{"market":"nse","holidays_of":[]}'"#;
    assert!(printed.contains(&format!("e2e-app run-once reads_a_market {input}\n")), "{printed}");
    assert!(printed.contains(&format!("e2e-app start reads_a_market {input} --preview\n")), "{printed}");
    assert!(printed.contains(&format!("e2e-app start reads_a_market {input}\n")), "{printed}");

    let (ok, printed) =
        support::e2e_app(&["run-once", "reads_a_market", "--input", r#"{"market":"nse","holidays_of":[]}"#]);
    assert!(ok, "the example input runs: {printed}");
}

#[test]
fn tasks_notes_the_date_and_dry_run_a_task_takes() {
    let (ok, printed) = support::e2e_app(&["tasks", "backfilled_day"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("Input: none"), "{printed}");
    assert!(printed.contains("--for-date <YYYY-MM-DD>"), "{printed}");
    assert!(printed.contains("e2e-app run-once backfilled_day\n"), "no --input without an input: {printed}");

    let (ok, printed) = support::e2e_app(&["tasks", "says_if_dry"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("--dry-run"), "{printed}");

    let (ok, printed) = support::e2e_app(&["tasks", "takes_a_day"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("Input: chrono::NaiveDate, as JSON (date)"), "a whole input of one type: {printed}");
    assert!(printed.contains(r#"--input '"<date>"'"#), "{printed}");
}

#[test]
fn tasks_shows_why_an_off_task_cannot_run() {
    let (ok, printed) = support::e2e_app(&["tasks", "switched_off"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("  off in this deployment: the tests switch it off\n"), "as check says it: {printed}");
    assert_eq!(printed.matches("the tests switch it off").count(), 1, "the reason once: {printed}");
    assert!(printed.contains("every start is refused, so there is no command to run it"), "{printed}");
    assert!(!printed.contains("run-once switched_off"), "no command that would be refused: {printed}");
}

#[test]
fn a_misspelt_task_name_gets_the_closest_name_in_every_command() {
    for command in ["tasks", "run-once", "start"] {
        let (code, error) = exit_and_error(&[command, "reads_a_markt"]);
        assert_eq!(code, Some(1), "{command}: {error}");
        assert!(
            error.contains("there is no task named reads_a_markt; did you mean reads_a_market?"),
            "{command}: {error}"
        );
        assert!(error.contains("Run `e2e-app tasks` to list every task."), "{command}: {error}");
        assert_eq!(error.matches("there is no task named").count(), 1, "said once: {error}");
    }
    let (code, error) = exit_and_error(&["run-once", "zzzzzz"]);
    assert_eq!(code, Some(1), "{error}");
    assert!(!error.contains("did you mean"), "nothing is close: {error}");
}

#[test]
fn a_missing_task_name_lists_the_tasks() {
    for command in ["run-once", "start"] {
        let (code, error) = exit_and_error(&[command]);
        assert_eq!(code, Some(2), "a usage mistake, as clap's: {error}");
        assert!(error.starts_with("error: say which task to run. The tasks are:\n"), "{command}: {error}");
        assert!(error.contains("reads_a_market"), "{error}");
        assert!(error.contains("Run `e2e-app tasks <name>` to see how to run one."), "{error}");
    }
}

#[test]
fn tasks_with_a_date_and_day_read_their_arguments() {
    let (ok, printed) = support::e2e_app(&["tasks", "backfilled_day", "--date", "2030-01-07"]);
    assert!(ok, "{printed}");
    assert!(printed.starts_with("backfilled_day on 2030-01-07, in pipeline "), "{printed}");
    assert!(printed.contains("\nWindow, in "), "{printed}");

    let (code, error) = exit_and_error(&["tasks", "backfilled_day", "--input", "1"]);
    assert_eq!(code, Some(2), "--input needs --date: {error}");

    let (ok, printed) = support::e2e_app(&["day", "2030-01-07"]);
    assert!(ok, "{printed}");
    assert!(printed.starts_with("2030-01-07 in "), "{printed}");
    assert!(printed.contains("Dated overrides and pauses are in the database"), "{printed}");
}
