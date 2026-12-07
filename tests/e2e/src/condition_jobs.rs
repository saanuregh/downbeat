//! Jobs for tests of conditions, needs and program jobs.

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{FINISHED_DIR, Number, Text, shell};

/// A value with a key that decides its turn, and a flag that is left out of its comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Keyed {
    pub key: String,
    pub value: String,
    #[job_data(not_compared)]
    pub fail: bool,
}

/// Whether a run passes its `only_if`; left out of the comparison, so `if_changed` ignores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct OrderCase {
    pub tag: String,
    #[job_data(not_compared)]
    pub passes: bool,
}

/// Fails while a `fail-done-recently` file is in the app's finished directory; needed by
/// `done_within`.
#[job]
pub async fn done_recently(_run: Run) -> JobResult<()> {
    if let Some(dir) = std::env::var_os(FINISHED_DIR)
        && std::path::Path::new(&dir).join("fail-done-recently").exists()
    {
        return Err(JobError::msg("told to fail"));
    }
    Ok(())
}

/// Needs a success of `done_recently` in the last four seconds, and is skipped without it.
#[job]
pub async fn needs_recent_success(_run: Run, input: Number) -> JobResult<Number> {
    Ok(input)
}

/// Its `only_if` appends a line to `<input>.only_if` and is true; its need, a success of
/// `done_recently` within four seconds, is not met in a fresh database.
#[job]
pub async fn counts_its_tests(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

fn count_in(input: &Text, what: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}.{what}", input.text)) {
        let _ = writeln!(file, "called");
    }
}

fn counted_only_if(input: &Text) -> bool {
    count_in(input, "only_if");
    true
}

/// Hands its input to `checked_in_order`.
#[job]
pub async fn order_parent(_run: Run, input: OrderCase) -> JobResult<OrderCase> {
    Ok(input)
}

fn passes(input: &OrderCase) -> bool {
    input.passes
}

/// `only_if` passes, a need of `done_recently` within ten seconds, and
/// `if_changed`, after `order_parent`.
#[job(if_changed)]
pub async fn checked_in_order(_run: Run, input: OrderCase) -> JobResult<OrderCase> {
    Ok(input)
}

/// Hands its input to `changed_per_key`.
#[job]
pub async fn keyed_parent(_run: Run, input: Keyed) -> JobResult<Keyed> {
    Ok(input)
}

/// One run per key at a time, `if_changed`, after `keyed_parent`; fails when told to.
#[job(one_per = key, if_changed)]
pub async fn changed_per_key(_run: Run, input: Keyed) -> JobResult<Keyed> {
    if input.fail {
        return Err(JobError::msg("told to fail"));
    }
    Ok(input)
}

/// Writes what its program received into the directory its input names: `env` (every exported
/// variable), `stdin`, and one file per variable it checks.
#[program]
pub fn shows_what_it_gets(input: Text) -> Program {
    shell(
        r#"export -p > "$DIR/env"
IFS= read -r line || true
printf '%s' "$line" > "$DIR/stdin"
printf '%s' "$E2E_PASSED" > "$DIR/E2E_PASSED"
printf '%s' "$JOB_RUN_ID" > "$DIR/JOB_RUN_ID"
printf '%s' "$JOB_ATTEMPT" > "$DIR/JOB_ATTEMPT"
printf '%s' "$JOB_DRY_RUN" > "$DIR/JOB_DRY_RUN""#,
    )
    .pass_env(["E2E_PASSED", "E2E_NOT_SET"])
    .env("DIR", input.text)
}

/// Takes its input as one argument.
#[program]
pub fn takes_a_value(input: Text) -> Program {
    shell("exit 0").args(["sh"]).arg(input.text)
}

/// Takes its input as one argument, which may be an option.
#[program]
pub fn takes_an_option(input: Text) -> Program {
    shell("exit 0").args(["sh"]).arg(input.text).values_may_be_options()
}

/// Fails with a secret on standard error.
#[program]
pub fn fails_with_a_secret() -> Program {
    shell("echo 'the password is hunter2' >&2; exit 4")
}

/// Fails with standard error that makes the test product's `redact` hook panic.
#[program]
pub fn breaks_redact() -> Program {
    shell("echo 'this breaks redact' >&2; exit 4")
}

pub(crate) fn condition_rules_jobs(pipeline: &mut Pipeline) {
    pipeline.job(done_recently);
    pipeline.job(needs_recent_success).needs(done_recently.done_within(4.seconds()));
    pipeline.job(counts_its_tests).only_if(counted_only_if).needs(done_recently.done_within(4.seconds()));
    pipeline.job(order_parent);
    pipeline.job(checked_in_order).after(order_parent).only_if(passes).needs(done_recently.done_within(10.seconds()));
    pipeline.job(keyed_parent);
    pipeline.job(changed_per_key).after(keyed_parent);
    pipeline.job(shows_what_it_gets);
    pipeline.job(takes_a_value);
    pipeline.job(takes_an_option);
    pipeline.job(fails_with_a_secret);
    pipeline.job(breaks_redact);
}
