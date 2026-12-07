# Sizing

For operators deciding how many workers, slots and connections to run. It covers queues and
slots, database connections, memory limits, and what the database keeps.

## Queues and slots

A **queue** is a lane runs wait in, named by the job's `queue` policy (default `default`). A
**slot** runs one run at a time; each function run gets a new child process.

- `--queues heavy=1,default=8` gives a worker one slot on `heavy` and eight on `default`. Each
  queue needs at least one slot. A queue's capacity is the sum of its slots across all workers.
- Within a queue, a slot claims the due run with the highest priority, and the oldest among equals.
  Priority is strict, so a steady supply of high-priority runs can starve a low-priority one. The
  remedy is a separate queue.
- Each idle slot polls its queue once a `poll` (default 1 s), so a due run starts within about a
  second. A longer `poll` lowers the database load of idle slots and delays starts.
- Put heavy jobs on their own queue, so their slots, memory and machines are sized apart.
- Every queue needs a running worker. A run whose queue no worker serves waits as
  `no_free_worker`, and the Queues screen says "No running worker serves this queue."
- A slot starts a child process for each function run, after it claims the run, so an idle slot
  costs no child, and each run waits for its child to start. Each busy child costs memory on the
  worker's machine; size the machine for its slots.
- Each child builds the dependencies its run takes (`definition.provide(…)`), so a worker with
  eight busy slots holds eight sets of them. Keep them small, and a dependency's own connection
  pool small too.

## Connections

| Pool | Size |
| --- | --- |
| The engine's pool, in every process | 8, plus one for every two slots, at most 40. Set it with `--connections` or `DOWNBEAT_CONNECTIONS`. |
| A worker's heartbeat pool | 2 more, so a busy engine pool never delays a lease renewal. |
| `<binary> health` | 1 while it runs. |
| `InAppClient` | 4. |
| The product's own dependencies | Whatever they open, once per busy child. |

- Lower `--connections` when your Postgres allows fewer connections in all, or put a connection
  pooler in front of it.
- Fewer, larger workers use fewer connections than many small ones, because the engine pool stops
  growing at 40.
- Every engine connection has a 60-second statement timeout and the application name `downbeat`.

## Memory limits

There are three layers, and none needs any privilege:

| Layer | What it does | Active |
| --- | --- | --- |
| 1. Protect the worker | Each child is the kernel's preferred victim (`oom_score_adj` 1000), so when the machine or container runs out of memory, the kernel kills a job and not the worker. | Always |
| 2. Sampling | Every two seconds the worker adds up, from `/proc`, the resident memory of every process in each run's process group: the child or program and everything it started. Above the job's `max_memory` it kills the group, and the run fails as `out_of_memory`. | When the job sets `max_memory` |
| 3. One slot per container | The container's memory limit is the job's limit, and its CPU is the job's CPU. | When you deploy a queue that way: `--queues heavy=1` in a container sized for the job |

Sampling has gaps:

- A process that allocates fast can pass its limit between two samples.
- A process that leaves its group (with `setsid`, as a daemon does) is not counted.
- Memory that processes share counts once for each.

Use layer 3 when a job needs an exact limit. downbeat has no CPU limit; a job that needs one runs
on a one-slot worker in a container with a CPU limit.

## What the database keeps

The reaper prunes once an hour, in every process with a role.

| What | Kept |
| --- | --- |
| Finished runs | A whole chain at a time, by the policies of its first job: until it is older than `keep_runs_for` (default 30 days), and, when `keep_runs_at_most` is set, while it is among that many newest chains whose first run did not fail. A chain that is unfinished, waits for `on_event`, or holds a job's latest success stays. |
| Backfills that have ended | 30 days after they were started. |
| Dated overrides | Until their date is 30 days past. |
| Idempotency keys | 7 days. |
| Audit entries | 1 year. |
| Ended pauses | Deleted within the hour. |
| Workers not seen | Their rows go after a day. |

The report and every list read only what is kept, so a short retention also shortens what the
[Report](../operate/screens.md) can count.

What the engine costs at scale, measured, is in [Performance](../engine/performance.md).
