# Program tasks

For product developers running work that is not in Rust. It covers program tasks and a program run
as one step of a task. Its words are defined in the [glossary](../reference/glossary.md).

A program task is a task whose work is done by another program: code that is not Rust, or not ported
yet. It is scheduled, linked, retried and observed like any other task. A program reports only its
exit status, so a program task's output is `()`.

```rust
const HEAVY: Queue = Queue::named("heavy");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Export { pub date: NaiveDate, pub region: String }

#[program]
fn export_ledger(input: Export) -> Program {
    Program::new("./bin/ledger")
        .args(["export", "--date"])
        .arg(input.date)
        .args(["--region"])
        .arg(input.region)
        .pass_env(["DATABASE_URL"])
        .dir("/opt/ledger")
}

pipeline.task(export_ledger).queue(HEAVY);
```

The function is not async, takes only its input (one that reads its run's date takes
`date: ForDate` first, and one that supports dry runs takes `dry_run: DryRun` after its date,
before its input), and does not do
the work. Its settings are on its pipeline entry, as for any task. It describes the program to start. The worker calls it in its own process,
so it must be quick.

| Rule | Detail |
| --- | --- |
| Arguments | `.args([…])` takes fixed words and options, written in the code: it accepts only string literals (`&'static str`), so a value cannot pass through it unchecked. `.arg(value)` takes exactly one value, whatever it contains. There is no shell. A value that begins with `-` fails the run (`bad_input`), unless the program calls `.values_may_be_options()`, so a value cannot smuggle in an option. |
| Environment | The program starts with an empty environment. It gets only: the variables named in `.pass_env([…])` or `.pass_secret_env([…])`, copied from the worker when set there; those the definition names for every program with `pass_env` or `pass_secret_env`; `.env(name, value)`; and `TASK_RUN_ID`, `TASK_ATTEMPT`, `TASK_DRY_RUN` (`1` or `0`), and `TASK_DATE`, the run's date. With none of the first three it has no `PATH`; `check` warns about such a program task when it takes no input. |
| Input | The whole input is written as JSON to its standard input. |
| Ending | Exit status 0 is success. Status 75 (`EXIT_NOT_READY`) means not ready, and status 76 (`EXIT_SKIP`) skips the run (`task_skipped`); the last line of standard error is the reason for either. 75 and 76 are sysexits' `EX_TEMPFAIL` and `EX_PROTOCOL`, so a program that wraps a third-party tool should map the tool's exit statuses. Any other status fails the run as `exit_code`, or `signal` when a signal killed it. A program that cannot start fails as `error`. Each is retried like an `Error`. |
| Output | None: a program task's output is `()`, and a task linked after it receives `()`. A program that makes data leaves it where the next task reads it, such as a file or a table. |
| Standard streams | Standard output passes on to the worker's and is never stored. Standard error passes on to the worker's too, and its last 16 KiB is stored with a failed run. Both are redacted first, as the next row says. |
| Secrets | Each line of standard output and standard error is redacted before it reaches the worker's log or the stored tail: the value of every secret variable (`pass_secret_env`, the program's or the definition's) is replaced with `[redacted]`. Values under 4 bytes are not hidden. A line over 64 KiB is read in pieces of about 64 KiB, and a value split between two pieces is still hidden. |
| Stopping | At a timeout or a cancel, the program's process group gets SIGTERM, then SIGKILL after the grace period. A lost lease kills the group at once, even during the grace period. Anything it leaves running in its process group is killed when it exits. |
| Not available | Progress, warnings and checkpoints. Another attempt starts the program again. |

When the program's work is ported later, `#[program]` becomes `#[task]` on a function of the same
name. Its history and its place in every pipeline carry over.

## A program as one step of a task

A task that does one step of its work in a program runs it with `run.run_program(program)`, which
takes the same `Program` a program task returns:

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

- The program runs as a program task's does: the same rules for arguments, environment (`TASK_*`
  describe this run), and redacted standard output and error. Its standard input is empty, while
  a program task's is its input as JSON; pass what a step needs as arguments or variables.
- It reports only its exit status: status 0 returns `Ok(())`, 75 returns `not_ready`, 76 returns
  `skip`, and any other failure an error. Returned with `?`, each ends the run as a program task's
  would. The function can also handle them itself; `error.outcome()` tells them apart. Data the
  program makes, the task reads from where the program left it, as the file above.
- A value that looks like an option fails the run as `bad_input`, as a program task's does.
- The program runs in the run's process group, so the task's `timeout` covers it,
  and it is stopped with the run. A step called after the run was asked to stop starts nothing and
  returns an error. Either error, returned, leaves the run's stop to decide how it ends.
- `run-once` runs it for real. A test run does not; see [Testing](testing.md#program-steps).
