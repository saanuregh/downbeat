# Reading runs

For people who handle runs day to day. It explains a run's status, the reason codes beside it,
and what to do about each. What you can do to a run is in [Actions](actions.md); where the console
shows it is in [Screens](screens.md).

Every run, and every gap where a run might have been, has a `reason`: one plain sentence that says
what is happening or what happened, and why, such as "Skipped: input unchanged since the run at
19:15." Lists show it, not only the run's own page, and `on_event` receives it. Start there.

## Statuses

| Status | Meaning |
| --- | --- |
| `queued` | Waiting to be claimed; `queued_because` says why. |
| `running` | Claimed by a worker: being prepared, or its function is running. |
| `succeeded` | The function returned an output, or a person marked the run as succeeded. |
| `skipped` | It did not do its work; `skipped_because` says why. |
| `failed` | It failed for good; `failed_because` says how. |
| `cancelled` | Someone cancelled it, or its chain or backfill. |
| `expired` | It did not start in time: its schedule's occurrence expired first, or its date's latest start (the job's `not_after` rule) had passed when a worker picked it up. The reason says which. |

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
    running --> expired: past its date's latest start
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
need written with `.or_wait()` is unmet, when it failed and has another attempt, when its worker
shuts down, or when its worker is lost and the reaper takes it back. `queued_because` says which.

## Why a run waits: `queued_because`

| Value | Meaning | What to do |
| --- | --- | --- |
| `no_free_worker` | Due, and waiting for a slot. The reason says whether every slot on the queue is busy or no running worker serves the queue. Also a run just released by a shutdown, or taken back from a worker lost before its function started. | Add slots or workers for the queue, or check that a worker serving it runs. |
| `waiting_turn` | Another run holds its turn: the same work, the whole job with `one_at_a_time`, or the same value with `one_per`. The reason names the run it waits for. | Usually nothing. If the holder is stuck, look at it. |
| `paused` | Its job or queue is paused, or everything is. The reason says by whom, until when, and why. | Resume when ready. |
| `need_not_met` | A need written with `.or_wait()` is not met yet. It is checked again every `recheck_every`. | Look at the needed job. **Check now** checks again at once. |
| `not_ready` | The function returned `not_ready`, or the program exited with status 75. The reason gives its message and the next check. | **Check now** checks again at once. |
| `backing_off` | A call failed and the next attempt waits for its backoff. The reason gives the error and when the next attempt is. | **Check now** runs it at once. |
| `scheduled_later` | Started with a `not_before` that has not come yet, or its date is not ready yet by the job's `not_before` rule; the reason says until when. | Nothing; or start it again with **Ignore conditions** to run it now. |

`paused`, `waiting_turn` and `no_free_worker` are worked out when you read the run. The others were
stored when the run was queued.

## Why a run was skipped: `skipped_because`

| Value | Meaning |
| --- | --- |
| `job_skipped` | The function returned `skip("…")`, or a program exited with status 76; the reason is the last line of its standard error. |
| `condition_false` | An `only_if` condition was false; the reason names it. |
| `need_not_met` | A need was not met, and the need does not wait. |
| `input_unchanged` | `if_changed`: the input equals the input of the job's last success (for the same date, for a dated job). |
| `not_latest_date` | A `latest_date_only` job's run is for a date older than one it has already succeeded for. |
| `date_off` | The run's date is not one of the job's: its `dates` rule turns it off, and the reason gives the rule's. An undated job's run is for the date it was created. |

## How a run failed: `failed_because`

| Value | Meaning | Retried? |
| --- | --- | --- |
| `error` | The function returned an error; the run's page shows the error chain. Also a program that could not be started; the reason says why. | While attempts remain (`retry_on` lists `Error` by default) |
| `panic` | The function panicked. Also a panic in code the worker calls for the run: a condition, a link's `map`, the input type, a program job's function or its output type. | Never |
| `crash` | The child process died without the worker killing it: an abort, a signal, the kernel's out-of-memory killer. Also a worker that stopped renewing its lease while the function ran; the reason names the lost worker. | Only with `Crash` in `retry_on` |
| `out_of_memory` | The worker killed the process group above the job's `max_memory`. | Only with `OutOfMemory` in `retry_on` |
| `timeout` | The function ran past its timeout. Also preparing the run, or a program job's function or output check, taking longer than the timeout. | Only with `Timeout` in `retry_on` |
| `exit_code` | A program exited with a status other than 0, 75 or 76. The run's page shows the end of its standard error. | Like `error` |
| `signal` | A program was killed by a signal the worker did not send. | Like `error` |
| `bad_input` | The input did not fit the job's type, a link's data did not fit, or a program's argument looked like an option. | Never |
| `bad_output` | A program's output was not JSON or did not fit its type: a program job's, or a program step's (`run.run_program`). | Never |
| `output_too_large` | The output was over 64 KiB. | Never |
| `job_failed` | The function returned `fail("…")`; the reason is its message. | Never, whatever `retry_on` says |
| `need_not_met` | A need written with `.or_fail()` was not met. | Never |
| `gave_up` | Still queued `give_up_after` after it was created and after it was due. The reason ends with the last reason it was queued for. | Never |
| `job_not_registered` | No running worker has had this job in its build for an hour. Usually a job that was removed or renamed. | Never |

## Attempts, calls and interruptions

- "Attempt 2 of 3" counts failed calls, a lost worker's call among them. A wait, or an interruption
  by a deploy, is not an attempt.
- `calls` counts every time the function was called; `interruptions` counts the shutdowns that
  interrupted it.
- The run's page lists its last ten calls, each with the worker and build that made it and how it
  ended: `succeeded`, `skipped`, `not_ready`, `cancelled`, `interrupted`, `worker_lost`, or one of
  the failures above.

## Who started it: `started_by`

| Value | Started by |
| --- | --- |
| `schedule` | A schedule's occurrence. |
| `link` | A parent run in the same chain. |
| `person` | A person, in the console. |
| `client` | A program with an API key, or code in the product through `InAppClient`. |
| `backfill` | A backfill. |
| `job` | Another job, through `run.start`. |

The run's page names the person or program, and the schedule when someone ran a schedule now.

## A dated job's dates

The API's `jobs.get` lists a [dated job](../build/jobs.md#dated-jobs)'s last 30 dates in
`recent_dates`, each with where it stands:

| State | Meaning |
| --- | --- |
| `succeeded`, `failed`, `skipped` | How the latest finished run for the date ended. |
| `queued`, `running` | A run for the date is unfinished. |
| `missing` | No run did or decided the date's work; cancelled and expired runs count as none. |
| `off` | Not one of the job's dates: its `dates` rule turns it off. |
