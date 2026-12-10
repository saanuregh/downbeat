//! Tasks for tests of programs: a program run as one step of a task (`run.run_program`), and
//! `check`'s warning about a program that passes no environment.

use downbeat::prelude::*;

use crate::{AppState, Text, shell};

/// Names no `pass_env` and no `env`, so `check` warns that its program starts with an empty
/// environment.
#[program]
pub fn passes_no_environment() -> Program {
    Program::new("/bin/sh").args(["-c", "exit 0"])
}

/// Runs a program step that writes its run id and attempt, and whether a variable the worker has
/// but does not pass reached it, to `step` in the directory its input names; then reads that file
/// back as its output.
#[task]
pub async fn runs_a_step(run: Run, input: Text) -> TaskResult<Text> {
    run.run_program(
        shell(r#"printf '%s %s %s' "$TASK_RUN_ID" "$TASK_ATTEMPT" "${E2E_FINISHED_DIR:-unset}" > "$DIR/step""#)
            .env("DIR", &input.text),
    )
    .await?;
    let written = std::fs::read_to_string(std::path::Path::new(&input.text).join("step"))?;
    Ok(Text { text: format!("{written} (used)") })
}

/// A dated task whose program step fails unless `TASK_DATE` is the run's date.
#[task]
pub async fn runs_a_dated_step(run: Run, date: ForDate) -> TaskResult<()> {
    run.run_program(
        shell(r#"[ "$TASK_DATE" = "$EXPECTED" ] || { echo "TASK_DATE is '$TASK_DATE'" >&2; exit 1; }"#)
            .env("EXPECTED", *date),
    )
    .await
}

/// Passes its input to a program step as a value.
#[task]
pub async fn passes_a_value_to_a_step(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(shell("exit 0").args(["sh"]).arg(input.text)).await
}

/// Its program step says it is not ready (exit 75).
#[task]
pub async fn step_not_ready(run: Run) -> TaskResult<()> {
    run.run_program(shell("echo 'the feed is late' >&2; exit 75")).await
}

/// Its program step fails with the value of `E2E_SECRET`, which it passes as a secret, on standard
/// error.
#[task]
pub async fn step_fails_with_a_secret(run: Run) -> TaskResult<()> {
    run.run_program(shell("echo \"the password is $E2E_SECRET\" >&2; exit 4").pass_secret_env(["E2E_SECRET"])).await
}

/// Its program step writes `<own pid> <helper pid>` to `pids` in the directory its input names,
/// then waits on a helper; asked to stop, it writes `term` there first.
#[task]
pub async fn step_sleeps(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(
        shell(r#"trap 'echo stopped > "$DIR/term"; exit 143' TERM; sleep 300 & echo "$$ $!" > "$DIR/pids"; wait"#)
            .env("DIR", input.text),
    )
    .await
}

/// Its program step fails when descriptor 3 (the child's socket to the worker) is open in it.
#[task]
pub async fn step_looks_for_descriptor_3(run: Run) -> TaskResult<()> {
    run.run_program(shell(r#"[ -e "/proc/$$/fd/3" ] && { echo 'descriptor 3 is open' >&2; exit 1; }; exit 0"#)).await
}

/// Its program step says on standard error why there is nothing to do, and exits 76.
#[task]
pub async fn step_skips(run: Run) -> TaskResult<()> {
    run.run_program(shell("echo 'no file today' >&2; exit 76")).await
}

/// Its program step prints the value of `E2E_SECRET`, which it passes as a secret, to standard
/// output and standard error, and succeeds.
#[task]
pub async fn step_prints_secrets(run: Run) -> TaskResult<()> {
    run.run_program(
        shell("echo \"step stdout has $E2E_SECRET\"; echo \"step stderr has $E2E_SECRET\" >&2")
            .pass_secret_env(["E2E_SECRET"]),
    )
    .await
}

/// Its program step leaves a helper holding standard error open, then says it is not ready.
#[task]
pub async fn step_not_ready_with_a_helper(run: Run) -> TaskResult<()> {
    run.run_program(shell("sleep 5 & echo 'the feed is late' >&2; exit 75")).await
}

/// Runs two program steps at once, each sleeping for a minute.
#[task]
pub async fn two_steps_at_once(run: Run) -> TaskResult<()> {
    tokio::try_join!(run.run_program(shell("sleep 60")), run.run_program(shell("sleep 60")))?;
    Ok(())
}

/// Waits until the run is asked to stop, then runs a program step naming a program that does not
/// exist, and writes the step's error to `error` in the directory its input names: a step that
/// tried to start it says it could not be started.
#[task]
pub async fn step_after_stop(run: Run, input: Text) -> TaskResult<()> {
    run.until_asked_to_stop().await;
    let result = run.run_program(Program::new("/nonexistent/program")).await;
    if let Err(error) = result {
        std::fs::write(std::path::Path::new(&input.text).join("error"), error.message())?;
    }
    Ok(())
}

/// A program task whose function panics, so `check` cannot see its program.
#[program]
pub fn program_function_panics() -> Program {
    panic!("this program function panics on purpose")
}

pub(crate) fn program_steps_tasks(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(step_looks_for_descriptor_3);
    pipeline.task(step_not_ready_with_a_helper);
    pipeline.task(two_steps_at_once);
    pipeline.task(step_after_stop);
    pipeline.task(program_function_panics);
    pipeline.task(passes_no_environment);
    pipeline.task(runs_a_step);
    pipeline.task(runs_a_dated_step);
    pipeline.task(passes_a_value_to_a_step);
    pipeline.task(step_not_ready);
    pipeline.task(step_skips);
    pipeline.task(step_prints_secrets);
    pipeline.task(step_fails_with_a_secret);
    pipeline.task(step_sleeps);
}
