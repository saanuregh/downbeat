# 8. Operations

This chapter is for the people who keep jobs running: how to read what downbeat says, and what to
do about it. Every action here is available on the console's screens and in the
[HTTP API](../reference/http-api.md), and every action can be previewed first.

## Reading reasons

Every run, and every gap where a run might have been, has a `reason`: one plain sentence that
says what is happening or what happened, and why. Lists return it, not only the detail view, and
`on_event` receives it. Start there.

A run's `status` is one of:

| Status | Meaning |
| --- | --- |
| `queued` | Waiting to be claimed; `queued_because` says why. |
| `running` | Claimed by a worker: being prepared, or its function is running. |
| `succeeded` | The function returned an output, or a person marked the run as succeeded. |
| `skipped` | It did not do its work; `skipped_because` says why. |
| `failed` | It failed for good; `failed_because` says how. |
| `cancelled` | Someone cancelled it, or its chain or backfill. |
| `expired` | A scheduled or backfill run that was not started before its occurrence expired. |

How a run moves between them:

```mermaid
stateDiagram-v2
    direction LR
    [*] --> queued: started
    queued --> running: claimed
    running --> queued: back to the queue
    running --> succeeded
    running --> skipped
    running --> failed
    running --> cancelled
    queued --> cancelled: cancelled
    queued --> expired: past its expiry, never called
    queued --> failed: gave up, or no worker has its job
    succeeded --> [*]
    skipped --> [*]
    failed --> [*]
    cancelled --> [*]
    expired --> [*]
```

A running run goes back to the queue when another run holds its turn, when it is not ready or a
need is unmet with `.or_wait()`, when it failed and has another attempt, when its worker shuts
down, or when its worker is lost and the reaper takes it back. `queued_because` says which.

### `queued_because`

| Value | Meaning | What to do |
| --- | --- | --- |
| `no_free_worker` | Due, and waiting for a slot. The reason says whether every slot on the queue is busy or no running worker serves the queue. Also used for a run that was just released by a shutdown, or taken back from a worker lost before the function started. | Add slots or workers for the queue, or check that a worker serving it is running. |
| `waiting_turn` | Another run holds its turn: the same work, or the whole job with `one_at_a_time`, or the same value with `one_per`. The reason names the run it waits for. | Usually nothing. If the holder is stuck, look at it. |
| `paused` | Its job or its queue is paused, or everything is. The reason says by whom, until when, and why. | Resume when ready. |
| `need_not_met` | A need written with `.or_wait()` is not met yet. Checked again every `recheck_every`. | Look at the needed job. "Check now" re-checks at once. |
| `not_ready` | The function returned `not_ready`, or the command exited with 75. The reason gives its message and the next check. | "Check now" re-checks at once. |
| `backing_off` | A call failed and the next attempt waits for its backoff. The reason gives the error and the time of the next attempt. | "Check now" runs it at once. |
| `scheduled_later` | Started with `not_before`, which has not come yet; or its date is not ready yet by the job's `.not_before` rule, and the reason says until when. | Nothing; or start it with "ignore conditions" to run it now. |

`paused`, `waiting_turn` and `no_free_worker` are worked out when you read the run. The others
were stored when the run was queued, and apply while its next check time is in the future.

### `skipped_because`

| Value | Meaning |
| --- | --- |
| `job_skipped` | The function returned `skip("…")`, or a command wrote `{"skip": "…"}`. |
| `condition_false` | An `only_if` condition was false; the reason names it. |
| `need_not_met` | A need was not met, and the need does not wait. |
| `input_unchanged` | `.if_changed()`: the input equals the input of the job's last success (for the same date, for a dated job). |
| `not_latest_date` | A `latest_date_only` job's run is for a date older than one it has already succeeded for. |
| `date_off` | The run's date is not one of the job's: its `.dates` rule turns it off, and the reason gives the rule's. An undated job's run is for the date it was created. |

### `failed_because`

| Value | Meaning | Retried? |
| --- | --- | --- |
| `error` | The function returned an error. `error_chain` has the message. Also a command's program that could not be started; the reason says why. | While attempts remain (`Error` is in `retry_on` by default) |
| `panic` | The function panicked. Also a panic in code the worker calls for the run: a condition, a link's `map`, the input type, a command's function or its output type. | Never |
| `crash` | The child process died without the worker killing it: an abort, a signal, the kernel's out-of-memory killer. Also a worker that stopped renewing its lease while the function ran (the reason names the lost worker). | Only with `retry_on = [Crash, …]` |
| `out_of_memory` | The worker killed the process above `max_memory`. | Only with `Memory` in `retry_on` |
| `timeout` | The function ran past its timeout. Also when preparing the run, or a command's function or output check, took longer than the timeout. | Only with `Timeout` in `retry_on` |
| `exit_code` | A command's program exited with a status other than 0 or 75. `stderr_tail` has the end of its standard error. | Like `error` |
| `signal` | A command's program was killed by a signal it was not sent by the worker. | Like `error` |
| `bad_input` | The input did not decode into the job's type, a link's data did not fit, a command's argument looked like an option, or a command's output did not fit its type. | Never |
| `output_too_large` | The output was over 64 KiB. | Never |
| `need_not_met` | A need written with `.or_fail()` was not met. | Never |
| `gave_up` | Still queued `give_up_after` after it was created and after it was due (a start's `not_before`). The reason ends with the last reason it was queued for. | Never |
| `job_not_registered` | No running worker has had this job in its build for an hour. Usually a job that was removed or renamed. The hour counts from when the run was created, even for a start with a later `not_before`. | Never |

"Attempt 2 of 3" always counts failed calls, a lost worker's call among them. A wait or an
interrupted deploy is not an attempt. A run also reports how many times its function was called in
all (`calls`) and how often a shutdown interrupted it (`interruptions`), and its detail view lists
the last ten calls with the worker and build that made each; a lost worker's call ends
`worker_lost`.

## Pausing

Every pause is `PUT /v1/pauses/{kind}/{name}` with a `PauseRequest`, and `DELETE` on the same
path resumes it; `GET /v1/pauses` lists the active ones.

| Pause | Holds | Needs |
| --- | --- | --- |
| A schedule (`/v1/pauses/schedule/{name}`) | The schedule creates no runs. Its position still moves forward, so resuming releases no backlog. The job can still be started by hand. | `administer` |
| A job (`/v1/pauses/job/{name}`) | No worker claims any run of the job, however it was started. New runs are still created and wait, and same-work requests join them. | `administer` |
| A queue (`/v1/pauses/queue/{name}`) | No worker claims any run on the queue. | `administer` |
| Everything (`/v1/pauses/all`, "Pause everything" on the Queues screen) | No worker claims any run of any job, for an outage or maintenance. Schedules still create runs, which wait. | `administer` |

- A pause needs a note, and either an end time (`until`) or an explicit `until_resumed: true`.
  An end in the past is refused.
- Runs already executing are not interrupted.
- Runs held by a pause barely slow the other runs of their queue: a claim passes over them inside
  its index (on Postgres 17 or newer).
- When a job or queue is resumed, held runs are claimed as usual. Scheduled runs whose occurrence
  expired meanwhile end as `expired`.
- A pause that has ended stops applying at once, and is deleted within the hour.
- The preview of a schedule pause says how many occurrences will not run.

## Dated overrides

Turn a day off for one or more schedules. See
[schedules](04-schedules.md#a-dated-override-at-runtime). Add them on the Calendar screen or with
`POST /v1/overrides`, always after looking at the preview: it says how many occurrences the day
loses. An override for the same schedule and date replaces the earlier one.

## Backfills

A backfill runs a [dated job](02-jobs.md#dated-jobs) once for each date in a range: a scheduled
one, or one that only follows another, such as an upsert after an archive.

- Only a dated job can be backfilled, because only its runs do a given date's work. A
  `latest_date_only` job cannot be. The console offers Backfill on every other dated job.
- The dates are the job's valid dates: a date its `.dates` rule turns off is passed over. A rule
  that takes the input is asked with the input that date would start with. Dated overrides do not
  apply. A date that is not ready yet by the job's `.not_before` rule waits until it is.
- The job's other input (a market, a broker) is given once and is the same for every date. The
  console fills it in from one of the job's schedules; through the API, send `input`, or name a
  `schedule` to take each date's input from its `.input`, as that schedule would have on the
  date.
- One date at a time, in order. Each date is its own chain, and the runs that follow in it are
  for the same date. The next date starts when nothing in the current chain is queued or
  running.
- If any run in a date's chain failed, expired or was cancelled, the backfill stops there as
  `failed`, unless it was started with `continue_on_failure`.
- Backfill runs never join other work, and `if_changed` does not apply to them. Each is due when
  it is created and has no expiry, even when the backfill names a schedule: a person asked for
  it. `give_up_after` still applies.
- Its progress is stored, so it survives restarts. `GET /v1/backfills` shows the date it has
  reached: the one running, or once it has ended, the last it ran. Cancelling it cancels the date
  that is running.

## Retry, start again, or mark as succeeded

| Action | What it does | Use it when |
| --- | --- | --- |
| **Retry this step** (`/retry`) | A new run of the same job with the same input, in the **same** chain. When it ends, children that have not run yet in this chain start, so the pipeline continues from where it broke. Children that already ran are left alone. Refused in a cancelled chain. | A step failed for a passing reason. |
| **Restart from here** (a start of the job with the run's `input`, its date for a dated job, and `even_if_queued: true`) | A new chain from this job with the same input, so it and everything after it run again. The console's button sends this start; it is not offered for a linked run that ended before it was prepared, which has no input. | You fixed something upstream and want everything downstream recomputed. |
| **Run a schedule now** (`POST /v1/schedules/{name}/runs`) | A start of the schedule's job with the input the schedule gives a run now, such as one broker's read for today; it joins that work when it is already queued, and that run then [shows under no occurrence](03-pipelines.md#the-same-work-is-done-once) on the calendar. The preview shows the input, and says when today is off or the schedule is paused, neither of which holds it back. For a dated job on a day that is not one of its dates, the run is for its latest date that is ready, and the preview says so; a date the request names is kept, and a run for one the job does not have is skipped as `date_off`. The console's Run now button on a schedule card sends it. | A scheduled run failed or ran too early, and you want it again today without typing its input. |
| **Mark as succeeded** (`/mark-succeeded`) | Records a failed run as succeeded, with an output you supply (checked against the job's output type) and a required note. Its children start. The run says for ever who recorded the outcome. Needs `administer`. | You fixed the data by hand. |
| **Check now** (`/check-now`) | Makes a run that is `not_ready`, `need_not_met` or `backing_off` due at once. | You know what it waits for is there. |
| **Cancel a run** | A waiting run ends at once as `cancelled`. A running one is asked to stop at its next heartbeat (15 seconds by default) and killed after the grace period. Its `.after` children do not run. | |
| **Cancel a chain** | Everything queued or running in the chain is cancelled, and nothing more is created in it, not even `.after_any` children. | |

Retry needs a finished run. Neither a retry nor an `even_if_queued` start applies `if_changed`,
because a person asked for the work.

## Being told what happened

downbeat raises no alerts and exports no metrics itself. One callback on the definition lets your
product do that its own way:

```rust
definition.on_event(|delivery: EventDelivery| async move {
    if delivery.event.needs_attention() {
        alerts::page(&delivery.id, &delivery.event.summary()).await?;
    }
    metrics::record(&delivery.event);
    Ok::<_, anyhow::Error>(())
});

definition.log_link("https://logs.example.com/search?run={run_id}");
definition.redact(|stderr| stderr.replace(&secret_prefix(), "***"));
```

- `on_event` is called with `Event::Finished` for every finished run, carrying the same `RunView`
  the API's run list returns: the run id, job, pipeline, chain, schedule, queue, status and
  reasons, the warnings, who started it, whether it was a dry run, the input and output, the
  attempts, the times, who marked it as succeeded, and the log link. Check `run.dry_run` before paging. The
  status, reasons and starter are enums (`RunStatus`, `SkippedBecause`, `FailedBecause`,
  `StartedBy`), with an `Unknown` variant for a word a newer engine adds. A run marked as
  succeeded is delivered again, with the id `<run id>:marked`, so it can resolve an alert.
- `event.needs_attention()` says whether to tell someone now ([What to alert on](#what-to-alert-on)),
  and `event.summary()` is one plain sentence for the page: the job, schedule or worker and what
  happened, ending with the run's reason for a finished run.
- It is also called for each of these events:

  | Event | When |
  | --- | --- |
  | `WorkerLost` | A worker stopped renewing while a run's function executed; the run got another attempt or failed as `crash`. |
  | `RunInterrupted` | A run has been interrupted by shutdowns three or more times. |
  | `RunSlow` | A running function has gone past 1.5 times the 90th percentile of the job's last 20 successful durations (once at least five exist). Once per run. |
  | `JobOverdue` | A job with `expect_success_every` has not succeeded for that long. A job that has never run counts from when its first schedule was first registered, so a schedule that never fires is reported; one with no schedule and no run is never overdue. Once per lapse, and not while the job, its queue or everything is paused. |
  | `JobRecovered` | A job told `JobOverdue` has succeeded again, with when it was told overdue. Once per lapse; use it to resolve the overdue alert. |
  | `OccurrencesDropped` | A schedule's missed occurrences were dropped, with the count and the first and last. |
  | `ScheduleFailed` | Creating a schedule's run returned an error (for example a day rule's dependency could not be built, or the input does not fit the job). It is tried again a minute later; other schedules are not affected. |
  | `DatabaseUnreachable` | A worker could not renew a lease for a whole lease length and stopped its function. Sent once the database is back. |
  | `RequestRefused` | The control API refused a request, for example with 401, 403, 413 or 429. |

- `delivery.environment` names the scheduler's environment (`DOWNBEAT_ENVIRONMENT`), so a
  callback can send staging's alerts somewhere other than production's without reading the
  variable itself. It is `None` when the scheduler runs without an environment, which only a
  definition that lists no environments allows.
- The callback returns nothing when it cannot fail, or a `Result` whose error is any `Display`
  type.
- Every delivery comes from the scheduler role, from the database, **at least once**. A callback
  that fails (returns an error) or takes longer than 10 seconds is called again five minutes
  later; after a day of failures the delivery is dropped with a log line. Hand slow work to a
  task of your own rather than waiting for it in the callback. Use `EventDelivery.id` (the run id for a finished run) as a
  de-duplication key in anything that pages someone.
- If the definition sets no `on_event`, finished runs wait for no delivery, and pending deliveries
  that an earlier build left are discarded.
- `log_link` adds a link to your log system to every run the API returns and `on_event` receives.
  Every log line a function writes through `tracing` carries its `run_id`.
- `redact` runs over a failed command's standard error before its tail is stored.
  For secrets that live in environment variables, prefer `pass_secret_env` (on a program or the
  definition): downbeat then hides their values itself, in the worker's log too, which `redact`
  does not reach.

## A daily look

`GET /v1/report?days=7` (`Client::report(7)`, or the console's Report screen) shows each job's
last days in the definition's zone: runs and failures per day, the failure rate, the typical,
90th-percentile and longest time, and yesterday's failed runs and runs that succeeded with
warnings. It covers only the runs the history
still holds, so each job's `keep_runs_at_most` and `keep_runs_for` limit how far back its counts
reach: a job with a low `keep_runs_at_most` shows only the runs it keeps. Use it for a morning
check; use the callbacks above for anything that must wake someone.

The report reads every run of the days it shows on each request, so its time grows with your
volume: at 50,000 runs a day, about 0.4 s for 7 days and 1.6 s for 30
([performance](../performance.md), [decision 99](../decisions.md#99-the-report-is-read-from-the-history-on-each-request)).

## What to alert on

`Event::needs_attention()` is true for the rows marked **yes**; the rest are for a dashboard or a
morning look.

| Signal | Source | `needs_attention` | Suggested action |
| --- | --- | --- | --- |
| A run failed | `on_event` `Finished` with `status == RunStatus::Failed`, not a dry run | yes | Page for important jobs; read the reason. |
| A run succeeded with warnings | `on_event` `Finished` with `status == RunStatus::Succeeded` and `warnings` not empty, not a dry run and not marked as succeeded by a person | yes | Its work is done and its children ran; someone should fix what it warned about. Give it an alert title of its own per job, so a job that warns every run adds to one incident. |
| A job is overdue | `on_event` `JobOverdue` | yes | Set `expect_success_every` on every job whose absence matters. This catches schedules that stopped, schedule pauses left on, and chains that skip. `JobRecovered` resolves it. |
| Occurrences dropped | `on_event` `OccurrencesDropped` | yes | No scheduler was running; check scheduler deployments. |
| A schedule cannot fire | `on_event` `ScheduleFailed`; `ScheduleView.failing` and the console's Overview while it lasts | yes | A bug in the schedule's input or day rule. |
| A worker was lost | `on_event` `WorkerLost` | yes | Look for crashes or kills of worker machines. |
| The database was unreachable | `on_event` `DatabaseUnreachable` | yes | Look at the database and the network. |
| A run is slow | `on_event` `RunSlow` | no | Warn; it may be about to time out. |
| A run keeps being interrupted | `on_event` `RunInterrupted` | no | Add checkpoints, or deploy that worker less often. |
| Bursts of refused requests | `on_event` `RequestRefused` | no | A misconfigured caller, a wrong clock, or someone probing. |
| An overdue job succeeded again | `on_event` `JobRecovered` | no | Resolve the overdue alert. |
| Runs waiting with `no_free_worker` for long | `GET /v1/queues` (`longest_wait_seconds`) | | Add capacity. |
| `job_not_registered` failures | `on_event` `Finished` | yes | A job was removed while runs of it waited. |
