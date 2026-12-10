//! Tasks for tests of a program run as one step of a task (`run.run_program`).

use downbeat::prelude::*;

use crate::{AppState, Number, Text, shell};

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

/// Gives a program step its input as JSON with `.stdin(…)`, then runs one given no `.stdin`; each
/// writes the line it reads on standard input to a file in the directory its input names, `stdin`
/// and `no-stdin`.
#[task]
pub async fn step_reads_stdin(run: Run, input: Text) -> TaskResult<()> {
    let writes_a_line = |file: &str| {
        shell(r#"IFS= read -r line || true; printf '%s' "$line" > "$DIR/$FILE""#)
            .env("DIR", &input.text)
            .env("FILE", file)
    };
    run.run_program(writes_a_line("stdin").stdin(serde_json::to_value(&input)?)).await?;
    run.run_program(writes_a_line("no-stdin")).await
}

/// Gives its program step `.stdin(…)` twice.
#[task]
pub async fn step_given_stdin_twice(run: Run) -> TaskResult<()> {
    run.run_program(shell("exit 0").stdin("first").stdin("second")).await
}

/// Its program step exits with the status its input names as soon as it is asked to stop.
#[task]
pub async fn step_exits_when_asked_to_stop(run: Run, input: Number) -> TaskResult<()> {
    run.run_program(shell(r#"trap 'exit "$CODE"' TERM; sleep 60 & wait"#).env("CODE", input.n)).await
}

/// Its program step names a program that exists nowhere: by its name alone (`bare`), by its name
/// with the worker's `PATH` passed (`with PATH`), or by an absolute path (anything else).
#[task]
pub async fn step_names_a_missing_program(run: Run, input: Text) -> TaskResult<()> {
    let program = match input.text.as_str() {
        "bare" => Program::new("downbeat-e2e-missing"),
        "with PATH" => Program::new("downbeat-e2e-missing").pass_env(["PATH"]),
        "missing dir" => Program::new("sh").dir("/nonexistent/downbeat-e2e-dir"),
        _ => Program::new("/nonexistent/downbeat-e2e-missing"),
    };
    run.run_program(program).await
}

pub(crate) fn program_steps_tasks(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(step_looks_for_descriptor_3);
    pipeline.task(step_not_ready_with_a_helper);
    pipeline.task(two_steps_at_once);
    pipeline.task(step_after_stop);
    pipeline.task(runs_a_step);
    pipeline.task(runs_a_dated_step);
    pipeline.task(passes_a_value_to_a_step);
    pipeline.task(step_not_ready);
    pipeline.task(step_skips);
    pipeline.task(step_prints_secrets);
    pipeline.task(step_fails_with_a_secret);
    pipeline.task(step_sleeps);
    pipeline.task(step_reads_stdin);
    // Retries, so a run that fails once proves the refusal is never retried.
    pipeline.task(step_given_stdin_twice).retries(2);
    pipeline.task(step_exits_when_asked_to_stop);
    pipeline.task(step_names_a_missing_program);
}
