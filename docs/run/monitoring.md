# Monitoring

For operators wiring downbeat into alerts, metrics and logs. It covers the `on_event` callback,
every event, log links and redaction, the process logs, the daily report, and what to alert on.

downbeat raises no alerts and exports no metrics itself. One callback on the definition lets the
product do that its own way.

## The callback

```rust
definition.on_event(|delivery: EventDelivery| async move {
    if delivery.event.needs_attention() {
        alerts::page(&delivery.id, &delivery.event.summary()).await?;
    }
    metrics::record(&delivery.event);
    Ok::<_, anyhow::Error>(())
});

definition.log_link("https://logs.example.com/search?run={run_id}");
definition.redact(|line| line.replace(&secret_prefix(), "***"));
```

- `on_event` is called with `Event::Finished` for every finished run. It carries the same
  `RunView` the API's `runs.list` returns: the run id, job, pipeline, chain, schedule, queue,
  status and reasons, warnings, who started it, whether it was a dry run, the input and output,
  the attempts, the times, who marked it as succeeded, and the log link.
- A run a person marks as succeeded is delivered again, with the id `<run id>:marked`, so it can
  resolve an alert.
- Starts that joined other work are not delivered; the run they joined is.
- `event.needs_attention()` says whether to tell someone now ([What to alert on](#what-to-alert-on)).
- `event.summary()` is one plain sentence for the alert: the job, schedule or worker and what
  happened, ending with the run's reason for a finished run.
- `delivery.environment` names the server's `DOWNBEAT_ENVIRONMENT`, so a callback can send
  staging's alerts somewhere other than production's. It is `None` when the server runs without
  one, which only a definition that lists no environments allows.
- The callback returns nothing when it cannot fail, or a `Result` whose error is any `Display`
  type.
- Test a callback with `RunView::for_test(job, status)`; see [Testing](../build/testing.md).

### Delivery

- Every delivery comes from a server, from the database, **at least once**. Use
  `EventDelivery.id` as the de-duplication key in anything that pages someone. It is the run id
  for a finished run and the event's record number otherwise.
- A callback that returns an error, panics or takes longer than 10 seconds is called again five
  minutes later. After a day of failures the delivery is dropped, with an error in the server's
  log.
- Hand slow work to a task of your own rather than waiting for it in the callback.
- No server running means no deliveries. They wait in the database and arrive once one runs.
- A definition without `on_event` keeps no deliveries: finished runs wait for none, and those an
  earlier build left are discarded.

## Events

| Event | When |
| --- | --- |
| `Finished` | A run finished, or a failed run was marked as succeeded. |
| `WorkerLost` | A worker stopped renewing while a run's function executed. The run got another attempt or failed as `crash`. |
| `RunInterrupted` | A run has been interrupted by shutdowns three or more times; sent at each interruption from the third. |
| `RunSlow` | A running function has gone past 1.5 times the 90th percentile of the job's last 20 successful durations, once at least five exist. Once per run. |
| `JobOverdue` | A job with `expect_success_every` has not succeeded for that long. A job that has never run counts from its first run or from when its first schedule was first registered, so a schedule that never fires is reported. Once per lapse, and not while the job, its queue or everything is paused. |
| `JobRecovered` | A job told `JobOverdue` has succeeded again, with when it was told overdue. Once per lapse. |
| `OccurrencesDropped` | A schedule's missed occurrences were dropped because no server ran in time, with the count and the first and last. |
| `ScheduleFailed` | Creating a schedule's run failed, for example a day rule's dependency could not be built, or the input does not fit the job. It is tried again a minute later; other schedules go on. |
| `DatabaseUnreachable` | A worker could not renew a lease for a whole lease length and stopped its functions. Sent once the database is back. |

`Event` may gain variants, so a `match` on it needs a `_` arm.

## Log links and redaction

- `log_link` adds a link to your log system to every run the API and the console show and
  `on_event` receives. `{run_id}` is replaced with the run's id.
- Every log line a function writes through `tracing` carries its `run_id` and `job`.
- `redact` runs over each line of every program's standard output and standard error, program
  jobs' and steps' alike, before the line reaches the worker's log or the tail stored with a failed
  run. If it panics on a line, that line is withheld.
- For secrets in environment variables, prefer `pass_secret_env` on a program or the definition:
  downbeat then hides their values itself, before `redact` runs.

## Process logs

- Every command logs to standard error.
- `DOWNBEAT_LOG_FORMAT=json` writes JSON lines.
- `RUST_LOG` filters them; the default is `info,sqlx=warn`.
- Refused API calls log at `warn`. Sign-ins are in [Console setup](console.md#logs).

## The daily report

The Report screen, or the API's `report.get`, shows each job's last days in the definition's zone:
runs and failures per day, the failure rate, the median, 90th-percentile and longest time, and
yesterday's failed runs and runs that succeeded with warnings.

- It counts only the runs the history still holds, so each job's `keep_runs_for` and
  `keep_runs_at_most` limit how far back its counts reach.
- It reads every run of the days it shows on each request, so its time grows with your volume.
- Use it for a morning check; use `on_event` for anything that must wake someone.

## What to alert on

`Event::needs_attention()` is true for the rows marked **yes**. The rest are for a dashboard or a
morning look.

| Signal | Source | `needs_attention` | Suggested action |
| --- | --- | --- | --- |
| A run failed | `Finished` with `status == RunStatus::Failed`, not a dry run | yes | Page for important jobs; read the reason. |
| A run succeeded with warnings | `Finished` with `status == RunStatus::Succeeded` and `warnings` not empty, not a dry run and not marked by a person | yes | Its work is done and its children ran; someone should fix what it warned about. Give it an alert title of its own per job, so a job that warns on every run adds to one incident. |
| A job is overdue | `JobOverdue` | yes | Set `expect_success_every` on every job whose absence matters. This catches schedules that stopped, schedule pauses left on, and chains that skip. `JobRecovered` resolves it. |
| Occurrences dropped | `OccurrencesDropped` | yes | No server was running; check the server deployments. |
| A schedule cannot fire | `ScheduleFailed`; `ScheduleView.failing` and the console's Overview while it lasts | yes | A bug in the schedule's input or day rule. |
| A worker was lost | `WorkerLost` | yes | Look for crashes or kills of worker machines. |
| The database was unreachable | `DatabaseUnreachable` | yes | Look at the database and the network. |
| A job was removed while runs waited | `Finished` with `failed_because` `job_not_registered` | yes (it failed) | Start the runs again under the job's new name, or let them go. |
| A run is slow | `RunSlow` | no | Warn; it may be about to time out. |
| A run keeps being interrupted | `RunInterrupted` | no | Add checkpoints, or deploy that worker less often. |
| An overdue job succeeded again | `JobRecovered` | no | Resolve the overdue alert. |
| Runs waiting long for a slot | `queues.list`'s `longest_wait_seconds` and `queued_because` | | Add slots or workers ([Sizing](sizing.md)). |

Health checks for the processes themselves are in [Deploy](deploy.md#health-checks).
