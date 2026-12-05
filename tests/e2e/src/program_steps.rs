//! Jobs for tests of programs: a program run as one step of a job (`run.run_program`), a run's
//! whole process group measured against `max_memory`, and `check`'s warning about a program that
//! passes no environment.

use downbeat::prelude::*;

use crate::{Text, shell};

/// Builds a string of about 64 MiB and then spins.
const EAT_64_MIB: &str = r#"awk 'BEGIN { s = "x"; while (length(s) < 67108864) s = s s; while (1) {} }'"#;

/// A program whose shell stays small while a child it starts holds about 64 MiB, over the
/// program job's 32 MB limit. The shell waits for the child, so it is not replaced by it.
#[program(max_memory = 32.mib(), timeout = 20.seconds())]
pub fn hungry_helper() -> Program<()> {
    shell(&format!("{EAT_64_MIB}; exit 0"))
}

/// Names no `pass_env` and no `env`, so `check` warns that its program starts with an empty
/// environment.
#[program]
pub fn passes_no_environment() -> Program<()> {
    Program::new("/bin/sh").args(["-c", "exit 0"])
}

/// Runs a program step that writes its input text, its run id and attempt, and whether a variable
/// the worker has but does not pass reached it; then uses that output.
#[job]
pub async fn runs_a_step(run: Run, input: Text) -> JobResult<Text> {
    let written: Text = run
        .run_program(
            shell(
                r#"printf '{"text": "%s %s %s %s"}' "$TEXT" "$JOB_RUN_ID" "$JOB_ATTEMPT" "${E2E_FINISHED_DIR:-unset}" > "$JOB_OUTPUT_FILE""#,
            )
            .env("TEXT", input.text),
        )
        .await?;
    Ok(Text { text: format!("{} (used)", written.text) })
}

/// A dated job whose program step writes `JOB_DATE` as its output.
#[job]
pub async fn runs_a_dated_step(run: Run, date: ForDate) -> JobResult<Text> {
    let _ = date;
    run.run_program(shell(r#"printf '{"text": "%s"}' "$JOB_DATE" > "$JOB_OUTPUT_FILE""#)).await
}

/// Passes its input to a program step as a value.
#[job]
pub async fn passes_a_value_to_a_step(run: Run, input: Text) -> JobResult<()> {
    run.run_program(shell("exit 0").args(["sh"]).arg(input.text)).await
}

/// Its program step says it is not ready (exit 75).
#[job]
pub async fn step_not_ready(run: Run) -> JobResult<()> {
    run.run_program(shell("echo 'the feed is late' >&2; exit 75")).await
}

/// Its program step fails with a secret on standard error.
#[job]
pub async fn step_fails_with_a_secret(run: Run) -> JobResult<()> {
    run.run_program(shell("echo 'the password is hunter2' >&2; exit 4")).await
}

/// Its program step writes `<own pid> <helper pid>` to `pids` in the directory its input names,
/// then waits on a helper; asked to stop, it writes `term` there first.
#[job]
pub async fn step_sleeps(run: Run, input: Text) -> JobResult<()> {
    run.run_program(
        shell(r#"trap 'echo stopped > "$DIR/term"; exit 143' TERM; sleep 300 & echo "$$ $!" > "$DIR/pids"; wait"#)
            .env("DIR", input.text),
    )
    .await
}

/// Its program step's shell stays small while a child it starts holds about 64 MiB, over the
/// job's 32 MB limit.
#[job(max_memory = 32.mib(), timeout = 20.seconds())]
pub async fn step_eats_memory(run: Run) -> JobResult<()> {
    run.run_program(shell(&format!("{EAT_64_MIB}; exit 0"))).await
}

/// Its program step writes whether descriptor 3 (the child's socket to the worker) is open in it.
#[job]
pub async fn step_looks_for_descriptor_3(run: Run) -> JobResult<Text> {
    run.run_program(shell(
        r#"state=closed; [ -e "/proc/$$/fd/3" ] && state=open; printf '{"text": "%s"}' "$state" > "$JOB_OUTPUT_FILE""#,
    ))
    .await
}

/// Its program step says on standard error why there is nothing to do, and exits 76.
#[job]
pub async fn step_skips(run: Run) -> JobResult<()> {
    run.run_program(shell("echo 'no file today' >&2; exit 76")).await
}

/// Its program step writes its input text as its output, which must decode as a `Text`.
#[job]
pub async fn step_output_as_given(run: Run, input: Text) -> JobResult<Text> {
    run.run_program(shell(r#"printf '%s' "$OUT" > "$JOB_OUTPUT_FILE""#).env("OUT", input.text)).await
}

/// Its program step prints the value of `E2E_SECRET`, which it passes as a secret, and a password the
/// test product's `redact` hook hides, to standard output and standard error, and succeeds.
#[job]
pub async fn step_prints_secrets(run: Run) -> JobResult<()> {
    run.run_program(
        shell(
            "echo \"step stdout has $E2E_SECRET\"; echo 'step stdout says the password is hunter2'; \
             echo \"step stderr has $E2E_SECRET\" >&2; echo 'step stderr says the password is hunter2' >&2",
        )
        .pass_secret_env(["E2E_SECRET"]),
    )
    .await
}

/// Its program step leaves a helper holding standard error open, then says it is not ready.
#[job]
pub async fn step_not_ready_with_a_helper(run: Run) -> JobResult<()> {
    run.run_program(shell("sleep 5 & echo 'the feed is late' >&2; exit 75")).await
}

/// Gives up on a program step after half a second, dropping it, and succeeds.
#[job]
pub async fn abandons_a_step(run: Run) -> JobResult<()> {
    let step = run.run_program::<()>(shell("sleep 3"));
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), step).await;
    Ok(())
}

/// Runs two program steps at once, each sleeping for a minute.
#[job]
pub async fn two_steps_at_once(run: Run) -> JobResult<()> {
    tokio::try_join!(run.run_program::<()>(shell("sleep 60")), run.run_program::<()>(shell("sleep 60")))?;
    Ok(())
}

/// Waits until the run is asked to stop, then runs a program step naming a program that does not
/// exist, and writes the step's error to `error` in the directory its input names: a step that
/// tried to start it says it could not be started.
#[job]
pub async fn step_after_stop(run: Run, input: Text) -> JobResult<()> {
    run.cancelled().await;
    let result = run.run_program::<()>(Program::new("/nonexistent/program")).await;
    if let Err(error) = result {
        std::fs::write(std::path::Path::new(&input.text).join("error"), error.message())?;
    }
    Ok(())
}

/// Its program step writes 70 000 bytes of output, over the 64 KiB limit.
#[job]
pub async fn step_writes_too_much(run: Run) -> JobResult<()> {
    run.run_program(shell(r#"head -c 70000 /dev/zero | tr '\0' a > "$JOB_OUTPUT_FILE""#)).await
}

/// A program job whose function panics, so `check` cannot see its program.
#[program]
pub fn program_function_panics() -> Program<()> {
    panic!("this program function panics on purpose")
}

pub(crate) fn program_steps_jobs(pipeline: &mut Pipeline) {
    pipeline.job(step_looks_for_descriptor_3);
    pipeline.job(step_not_ready_with_a_helper);
    pipeline.job(abandons_a_step);
    pipeline.job(two_steps_at_once);
    pipeline.job(step_after_stop);
    pipeline.job(step_writes_too_much);
    pipeline.job(program_function_panics);
    pipeline.job(hungry_helper);
    pipeline.job(passes_no_environment);
    pipeline.job(runs_a_step);
    pipeline.job(runs_a_dated_step);
    pipeline.job(passes_a_value_to_a_step);
    pipeline.job(step_not_ready);
    pipeline.job(step_skips);
    pipeline.job(step_output_as_given);
    pipeline.job(step_prints_secrets);
    pipeline.job(step_fails_with_a_secret);
    pipeline.job(step_sleeps);
    pipeline.job(step_eats_memory);
}
