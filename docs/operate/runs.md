# Reading runs

For people who handle runs day to day. It explains a run's status, the reason codes beside it,
and what to do about each. What you can do to a run is in [Actions](actions.md); where the console
shows it is in [Screens](screens.md). Its words are defined in the [glossary](../reference/glossary.md).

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
| `expired` | It did not start in time: it passed the expiry its schedule's window stored on it (the schedule's `start_by`, its `finish_by` less one call, or its `start_within` after the occurrence; one interval for `every`), it waited in the queue past its task's `start_within` after it became due, or its latest start (the task's `start_by`, its `finish_by` less one call, or its `start_within`) had passed when a worker picked it up. The reason names the time function or `start_within`, or the due time and expiry, and ends with the reason it last waited for when the server ended it. It needs attention unless the run's view says `expired_quietly`: its task's entry says `.expire_quietly()`, or the schedule that made it does, as every `every` schedule does. |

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
    running --> expired: past its latest start
    queued --> cancelled: cancelled
    queued --> expired: past its expiry or start_within
    queued --> failed: no worker has its task
    succeeded --> [*]
    skipped --> [*]
    failed --> [*]
    cancelled --> [*]
    expired --> [*]
```

A running run goes back to the queue when another run holds its turn, when it is not ready, when
it failed and has a retry left, when its worker shuts down, or when its worker is lost and the
reaper takes it back. The reaper is the part of every downbeat process that takes back lost runs.
`queued_because` says which.

## Why a run waits: `queued_because`

| Why | Meaning | What to do |
| --- | --- | --- |
| No free slot (`no_free_worker`) | Due, and waiting for a slot. The reason says whether every slot on the queue is busy or no running worker serves the queue. Also a run just released by a shutdown, or taken back from a worker lost before its function started. | Add slots or workers for the queue, or check that a worker serving it runs. |
| Waiting its turn (`waiting_turn`) | Another run holds its turn. It does the same work; or it is running a try of the same task with the same input for another date; or the task allows one run at a time per value of an input field (`one_at_a_time_per`) and that run has the same value. The reason names the run it waits for. | Usually nothing. If the holder is stuck, look at it. |
| Paused (`paused`) | Its task or queue is paused, or everything is. The reason says by whom, until when, and why. | Resume when ready. |
| Not ready yet (`not_ready`) | The task said what it needs is not there yet, and it will check again later. In code, the function returned `not_ready`, or the program exited with status 75. The reason gives its message and the next check. | **Check now** checks again at once. |
| Waiting to try again (`backing_off`) | An attempt failed, and the next one waits for a pause the developer set (`retry_after`). The reason gives the error and when the next attempt is. | **Check now** runs it at once. |
| Not due yet (`scheduled_later`) | Started to wait until a later time (`wait_until`), or the earliest start for its date has not come yet (the task's `not_before`). The reason says until when, and names the time function. | Nothing; or start it again with **Ignore conditions** to run it now. |

Paused, waiting its turn and no free slot are worked out when you read the run. The others were
stored when the run was queued.

## Why a run was skipped: `skipped_because`

A skipped run did not do its work. Nothing that follows it in the chain runs.

| Why | Meaning |
| --- | --- |
| Nothing to do (`task_skipped`) | The task said there was nothing to do. The reason is its message. In code, the function returned `skip("…")`, or the program exited with status 76 and the reason is the last line of its standard error. |
| Input not accepted (`not_accepted`) | The task does not take this input: the input failed the task's own test of what it accepts (its `accepts` rule). The reason names the test. |
| Need not met (`need_not_met`) | The task needs another task to have succeeded first, and it had not. A dry run of it does not count. The reason names the needed task. |
| Parent output unchanged (`parent_output_unchanged`) | The run came after other runs in its chain (its parents), and the developer made that step happen only when they hand over something new (`.when_changed()` on the link). They handed over the same as before the task's last success through that link for the same date. The reason names the parents and when that success finished. A dry run's success does not count, and a start by hand is never skipped this way. |
| Not the latest date (`not_latest_date`) | The task runs only for its newest date (`latest_date_only`), and it already succeeded for a newer date than this run's, not as a dry run. |
| Date off (`date_off`) | The run's date is not one of the task's dates: the task's `dates` rule is false for it, and the reason names the rule, as in "Skipped: 2030-12-25 is not one of trading_days." |
| Already done (`already_done`) | The run came from a schedule whose times are tries at one piece of work (`.unless_already_done()`), and that work had already succeeded for its date, with the same input, by the run the reason names. When the work is already done as the schedule fires, the occurrence makes no run at all, and the calendar shows it skipped with the same reason. |
| Link not taken (`link_not_taken`) | The run came after other runs in its chain (its parents), and the developer made that step happen only sometimes (a `.when` rule on the link). For what the parents handed over, the answer was no. The reason names the parents and the rule. A start by hand is never skipped this way. |

## How a run failed: `failed_because`

Whether a failure gets another attempt depends on how many retries the task allows (`retries`, none
by default) and on which kinds of failure it retries (`retry_on`, every kind by default).

| How | Meaning | Tried again? |
| --- | --- | --- |
| Error (`error`) | The task's code reported an error; the run's page shows it, with its causes. Also a program that could not be started; the reason says why. | While attempts remain, unless the developer left `Error` out of `retry_on` |
| Panic (`panic`) | The task's code crashed with a panic (a Rust program's own crash). Also a panic in the product's code that the worker calls to prepare the run, such as the code that adapts a parent's output into this run's input (a link's `map`) or reads the input, or in a program task's function. | Never |
| Crash (`crash`) | The process running the task died without the worker stopping it: an abort, a signal, or the machine running out of memory. Also a worker that stopped responding while the task ran; the reason names the lost worker. | While attempts remain, unless the developer left `Crash` out of `retry_on` |
| Timeout (`timeout`) | The task ran past its time limit. Also preparing the run, or a program task's function, taking longer than the limit. | While attempts remain, unless the developer left `Timeout` out of `retry_on` |
| Exit code (`exit_code`) | A program ended with a failure status: any status other than 0, 75 or 76. The run's page shows the end of its standard error. | Like an error |
| Signal (`signal`) | A program was killed by a signal the worker did not send. | Like an error |
| Bad input (`bad_input`) | The input did not fit what the task takes, the data handed over from a parent did not fit, or a program's argument looked like an option. Also a dry run of a task that does not take `DryRun`, queued before a deploy: one queued before the task stopped supporting dry runs, or a child an older build created in a dry chain. | Never |
| Output too large (`output_too_large`) | The task's output was over 64 KiB. | Never |
| Task failed (`task_failed`) | The task said the run failed for good. The reason is its message. In code, the function returned `fail_without_retry("…")`. | Never, whatever `retry_on` says |
| Task not in the build (`task_not_registered`) | The build of the process that checked the run does not have its task, and the run waited 24 hours (the default `start_within`) after it was created and after it was due. Usually a task that was removed or renamed. During a long rolling deploy, an old build can end a new task's runs this way too. | Never |

## Attempts, calls and interruptions

- "Attempt 2 of 3" counts failed calls, a lost worker's call among them. A wait, or an interruption
  by a deploy, is not an attempt. The total is the task's `retries` plus the first try, so
  `.retries(2)` reads "of 3".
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
| `task` | Another task, through `run.start`, in an earlier version. No run starts this way now. |

The run's page names the person or program, and the schedule when someone ran a schedule now.

## A task's dates

Where each of a task's recent [dates](../build/dated-tasks.md) stands is in the API's `tasks.get`;
see [a task's dates](../integrate/api.md#a-tasks-dates).
