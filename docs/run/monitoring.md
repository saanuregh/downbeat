# Monitoring

For operators wiring downbeat into alerts, metrics and logs. It covers the `on_event` callback,
every event, log links and redaction, the process logs, the daily report, and what to alert on.

downbeat raises no alerts and exports no metrics itself. One callback on the definition lets the
product do that its own way.

## The callback

```rust
definition.on_event(|delivery: EventDelivery| async move {
    if delivery.event.needs_attention() {
        alerts::page(&delivery.event.group_key(), &delivery.event.summary()).await?;
    }
    metrics::record(&delivery.event);
    Ok::<_, anyhow::Error>(())
});

definition.log_link("https://logs.example.com/search?run={run_id}");
```

- `on_event` is called with `Event::Finished` for every finished run. It carries the same
  `RunView` the API's `runs.list` returns: the run id, task, pipeline, chain, schedule, queue,
  status and reasons, warnings, who started it, whether it was a dry run, whether it expired
  quietly, the input and output, the attempts, the times, who marked it as succeeded, and the log
  link.
- A run a person marks as succeeded is delivered again, with the id `<run id>:marked`, so it can
  resolve an alert.
- Starts that joined other work are not delivered; the run they joined is.
- `event.needs_attention()` says whether to tell someone now ([What to alert on](#what-to-alert-on)).
- `event.summary()` is one plain sentence for the alert: the task, schedule or worker and what
  happened, ending with the run's reason for a finished run.
- `event.group_key()` names what the event is about, such as "nightly failed" or "schedule hourly
  cannot fire", never a run, worker, time or reason. Use it as the alert's grouping or
  deduplication key, so a task that keeps failing adds to one open incident. A recovered task
  shares its overdue alert's key, and a run a person marks as succeeded its failure's key, so either
  can resolve that incident.
- The callback is a closure, so it can capture the deployment the definition is built for
  ([different deployments](../build/schedules.md#different-deployments)) and send staging's alerts
  somewhere other than production's.
- The callback returns nothing when it cannot fail, or a `Result` whose error is any `Display`
  type.
- Test a callback with `RunView::for_test(task, status)`; see [Testing](../build/testing.md).

### Delivery

- Every delivery comes from a server, from the database, **at least once**. Use
  `EventDelivery.id` as the de-duplication key in anything that pages someone. It is the run id
  for a finished run and the event's record number otherwise.
- A callback that returns an error, panics or takes longer than 10 seconds is called again five
  minutes later. After a day of failures the delivery is dropped, with an error in the server's
  log.
- Hand slow work to a tokio task of your own rather than waiting for it in the callback.
- No server running means no deliveries. They wait in the database and arrive once one runs.
- A definition without `on_event` keeps no deliveries: finished runs wait for none, and those an
  earlier build left are discarded.

## Events

| Event | When |
| --- | --- |
| `Finished` | A run finished, or a failed run was marked as succeeded. |
| `WorkerLost` | A worker stopped renewing while a run's function executed. The run got another attempt or failed as `crash`. |
| `TaskOverdue` | A task with `expect_success_every` has not succeeded for that long. A task that has never run counts from its first run, or from when its first schedule was first registered. So a schedule that never fires is reported. It is sent once per lapse. It is not sent while the task, its queue or everything is paused. |
| `TaskRecovered` | A task told `TaskOverdue` has succeeded again, with when it was told overdue. Once per lapse. |
| `OccurrencesDropped` | No server ran in time, so a schedule's missed occurrences were dropped. Only those its rule would have run count. It carries the count and the first and last. `at_least` says the count may be low (see below). |
| `ScheduleFailed` | Creating a schedule's run failed, for example its rule or its task's dates rule panicked, or the input does not fit the task. It is tried again a minute later; other schedules go on. |
| `DatabaseUnreachable` | A worker could not renew a lease for a whole lease length and stopped its functions. Sent once the database is back. |

`OccurrencesDropped.at_least` is true when counting stopped at 1,000 rule calls, or left out an
occurrence whose rule failed ([rule 8.8](../engine/spec.md#8-schedules-and-occurrences)).

## Log links and redaction

- `log_link` adds a link to your log system to every run the API and the console show and
  `on_event` receives. `{run_id}` is replaced with the run's id.
- Every log line a function writes through `tracing` carries its `run_id` and `task`.
- Pass secrets to programs with `pass_secret_env`, on a program or the definition: downbeat
  replaces their values with `[redacted]` in each line of every program's standard output and
  standard error, before the line reaches the worker's log or the tail stored with a failed run.

## Process logs

- Every command logs to standard error.
- `DOWNBEAT_LOG_FORMAT=json` writes JSON lines.
- `RUST_LOG` filters them; the default is `info,sqlx=warn`.
- Refused API calls log at `warn`. Sign-ins are in [Console setup](console.md#logs).

## The daily report

The Report screen, or the API's `report.get`, shows each task's last days in the definition's zone:
runs and failures per day, the failure rate, the median, 90th-percentile and longest time, and
yesterday's runs that need attention in three lists: failed, expired without `.expire_quietly()`,
and succeeded with warnings. Each run for which `needs_attention()` was true yesterday is in one of
them, up to the newest 50 of each kind; dry runs are in none.

- A day's cell names the first of its failed runs (red), its expired runs that need attention and
  its warned runs (both amber). Tasks with failures yesterday come first, then tasks with
  expiries that need attention.

- It counts only the runs the history still holds, so each task's `keep_runs_for` and
  `keep_chains_at_most` limit how far back its counts reach.
- It reads every run of the days it shows on each request, so its time grows with your volume.
- Use it for a morning check; use `on_event` for anything that must wake someone.

## What to alert on

`Event::needs_attention()` is true for the rows marked **yes**. The rest are for a dashboard or a
morning look; a row that is not an event is never delivered to `on_event`.

| Signal | Source | `needs_attention` | Suggested action |
| --- | --- | --- | --- |
| A run failed | `Finished` with `status == RunStatus::Failed`, not a dry run | yes | Page for important tasks; read the reason. |
| A run did not start in time | `Finished` with `status == RunStatus::Expired`, not a dry run and not `expired_quietly`; the report's expired list and the console's Overview | yes | A worker was down, busy or paused for too long, or the run was started too late for its date. Read the reason, which names the bound it missed. A task whose missed runs are routine says `.expire_quietly()` ([limits](../build/limits.md#a-run-that-does-not-start-in-time)), and so can a schedule for its own runs; an `every` schedule's runs always expire quietly. |
| A run succeeded with warnings | `Finished` with `status == RunStatus::Succeeded` and `warnings` not empty, not a dry run and not marked by a person | yes | Its work is done and its children ran; someone should fix what it warned about. Give it an alert title of its own per task, so a task that warns on every run adds to one incident. |
| A task is overdue | `TaskOverdue` | yes | Set `expect_success_every` on every task whose absence matters. This catches schedules that stopped, schedule pauses left on, and chains that skip. `TaskRecovered` resolves it. |
| Occurrences dropped | `OccurrencesDropped` | yes | No server was running; check the server deployments. |
| A schedule cannot fire | `ScheduleFailed`; `ScheduleView.failing` and the console's Overview while it lasts | yes | A bug in the schedule's rule or its task's dates rule. |
| A worker was lost | `WorkerLost` | yes | Look for crashes or kills of worker machines. |
| The database was unreachable | `DatabaseUnreachable` | yes | Look at the database and the network. |
| A task was removed while runs waited | `Finished` with `failed_because` [`task_not_registered`](../operate/runs.md#how-a-run-failed-failed_because) | yes (it failed) | Start the runs again under the task's new name, or let them go. |
| A run is slow | `slow` on a running run in `runs.list` and the console's Overview: it has run past 1.5 times the 90th percentile of the task's last 20 successful durations, once at least five exist | no (not an event) | Look at it; it may be about to time out. |
| A run keeps being interrupted | `interruptions` on the run in `runs.list` and the console; the reason quotes the error a function stopped with | no (not an event) | Add checkpoints, or deploy that worker less often. |
| An overdue task succeeded again | `TaskRecovered` | no | Resolve the overdue alert. |
| Runs waiting long for a slot | `queues.list`'s `longest_wait_seconds` and `queued_because` | no (not an event) | Add slots or workers ([Sizing](sizing.md)). |

Health checks for the processes themselves are in [Deploy](deploy.md#health-checks).
