# Running programs

For product developers running work that is not in Rust: code in another language, or not ported
yet. Its words are defined in the [glossary](../reference/glossary.md).

A task runs a program as one step of its work with `run.run_program(program)`. A task whose whole
work is a program describes it and runs it, and is scheduled, linked, retried and observed like any
other task:

```rust
const HEAVY: Queue = Queue::named("heavy");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Export { pub date: NaiveDate, pub region: String }

#[task]
async fn export_ledger(run: Run, input: Export) -> TaskResult<()> {
    let export = Program::new("./bin/ledger")
        .args(["export", "--date"])
        .arg(input.date)
        .args(["--region"])
        .arg(input.region)
        .pass_env(["DATABASE_URL"])
        .dir("/opt/ledger");
    run.run_program(export).await
}

pipeline.task(export_ledger).queue(HEAVY);
```

A task can also do work of its own around the program, and return what it read from where the
program left it:

```rust
#[task]
async fn read_instruments(run: Run, date: ForDate) -> TaskResult<usize> {
    let file = format!("/var/lib/scrips/{}.csv", *date);
    let fetch = Program::new("/opt/scrips/fetch").args(["--date"]).arg(*date).args(["--to"]).arg(&file);
    run.run_program(fetch.pass_env(["PATH", "HOME"])).await?;
    let rows = std::fs::read_to_string(&file)?.lines().count();
    run.progress(format!("{rows} scrips"));
    Ok(rows)
}
```

| Rule | Detail |
| --- | --- |
| Arguments | `.args([…])` takes fixed words and options, written in the code: it accepts only string literals (`&'static str`), so a value cannot pass through it unchecked. `.arg(value)` takes exactly one value, whatever it contains. There is no shell. A value that begins with `-` fails the run (`bad_input`) before the program starts, unless the program calls `.values_may_be_options()`, so a value cannot smuggle in an option. |
| Environment | The program starts with an empty environment. It gets only: the variables named in `.pass_env([…])` or `.pass_secret_env([…])`, copied from the worker when set there; those the definition names for every program with `pass_env` or `pass_secret_env`; `.env(name, value)`; and `TASK_RUN_ID`, `TASK_ATTEMPT`, `TASK_DRY_RUN` (`1` or `0`), and `TASK_DATE`, the run's date. With none of the first three it has no `PATH`. |
| Not found | A program named without a `/` that is not found, when neither the definition nor the program passes `PATH` or sets it with `.env`, fails with a hint on the same line: `the program could not be started (ledger: No such file or directory (os error 2)); it gets no PATH, so give its full path or pass PATH with .pass_env(["PATH"])`. |
| Standard input | `.stdin(text)` writes the text, any `Display` value such as a `serde_json::Value`, to the program's standard input, which is then closed. Without it the standard input is empty; the task's input is never sent by itself. `.stdin(…)` given twice fails the run without a retry before the program starts: "Failed: .stdin(…) is given twice, and the second would replace the first; keep one." |
| Ending | Exit status 0 returns `Ok(())`. Status 75 (`EXIT_NOT_READY`) returns `not_ready`, and status 76 (`EXIT_SKIP`) returns `skip`; the last line of standard error is the reason for either. 75 and 76 are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses. Any other status returns an error that fails the run as `exit_code`, or `signal` when a signal killed it. A program that cannot start returns an error that fails the run as `error`. Returned with `?`, each ends the run that way, and each failure is retried like an `Error`. |
| Output | None: a program reports only its exit status. A program that makes data leaves it where the task, or a task linked after it, reads it, such as a file or a table. |
| Standard streams | Standard output passes on to the worker's and is never stored. Standard error passes on to the worker's too, and its last 16 KiB is stored with a run that its failure ends. Both are redacted first, as the next row says. |
| Secrets | Each line of standard output and standard error is redacted before it reaches the worker's log or the stored tail: the value of every secret variable (`pass_secret_env`, the program's or the definition's) is replaced with `[redacted]`. Values under 4 bytes are not hidden. A line over 64 KiB is read in pieces of about 64 KiB, and a value split between two pieces is still hidden. |
| Stopping | The program runs in the run's child process and its process group, so the task's `timeout` covers it, and it is stopped with the run: SIGTERM, then SIGKILL after the grace period. A program that exits 0, 75 or 76 after the run was asked to stop returns that ending, because it finished or decided by itself; any other exit, or the SIGKILL, returns an error saying it was stopped. A step called after the run was asked to stop starts nothing and returns an error. Either error, returned, leaves the run's stop to decide how it ends. A lost lease kills the group at once, even during the grace period. Anything the program leaves running in the group is killed when the run's call ends. |
| `run-once` | Runs the program for real. A test run does not; see [Testing](testing.md#program-steps). |

## A step that may fail

A function that goes on after a failed step handles only the failure, and returns every other
ending: `error.outcome()` tells `not_ready` and `skip` apart from a failure, and
`run.asked_to_stop()` tells whether the run's stop caused it. Turning every error into a warning
would hide a wait, a skip and the stop.

```rust
/// Fetches each exchange's quotes; one exchange that fails does not stop the others.
#[task]
async fn fetch_quotes(run: Run, date: ForDate) -> TaskResult<u32> {
    let mut failed = 0;
    for exchange in ["nse", "bse"] {
        let fetch = Program::new("/opt/quotes/fetch").arg(exchange).stdin(*date);
        let Err(error) = run.run_program(fetch).await else { continue };
        if run.asked_to_stop() || !matches!(error.outcome(), Outcome::Failed(_)) {
            return Err(error);
        }
        run.warn(format!("{exchange}: {}", error.message()));
        failed += 1;
    }
    Ok(failed)
}
```
