# Scale

How downbeat behaves as workers, slots, queued runs and schedules grow, measured against a real
Postgres, and the limits found. The cost of single hot paths is in [Performance](performance.md).

## In short

- **Workers need no transport or broker.** Each idle slot claims from Postgres once a `poll`; one
  statement with `SKIP LOCKED` takes the most urgent run. That polling costs about 2% of one core at
  2,048 idle slots, and a claim costs the same with 100,000 or 1,000,000 runs queued.
- **One Postgres is far from the limit.** It claimed and ended about 6,000 runs a second with
  durable commits while sharing a laptop with its clients. Worker CPU, mostly starting a child per
  run, ran out first in every test, and more worker machines raise that.
- **The limits found were in the engine, and are fixed:** registering and firing many schedules,
  a thread per core in each idle slot's spare child, and a connection per slot.
- **Measured on one machine.** Several machines over a network, several schedulers at once and
  several queues are not measured yet; see [What was not measured](#what-was-not-measured).

[`tests/e2e/tests/measure_at_scale.rs`](../tests/e2e/tests/measure_at_scale.rs) climbs six ladders
until throughput stops growing. Run it with:

```sh
mise run measure-scale
```

The task's Postgres keeps its data in memory, so a commit costs no disk flush even with
`fsync=on`: compare its numbers with the `fsync=off` rows below. The other rows were measured
against a cluster on disk.

Measured on 2026-11-30 on one laptop (16 cores, 61 GB): a release build, Postgres 18 on the same
machine over TCP, `fsync=on` unless a row says otherwise, and the engine's default settings (poll
1 s, heartbeat 15 s, lease 3 min). Workers, children and Postgres share the 16 cores, so a step
that keeps the machine busy says more about the laptop than about Postgres; each row gives both.

## Claiming and ending runs, without children

Each claimer loops claim, then end as succeeded, on 400,000 queued runs.

| Claimers | Runs a second | Claim p50 / p95 | Postgres cores | Machine cores busy |
| --- | --- | --- | --- | --- |
| 8 | 596 | 7.0 / 8.3 ms | 0.5 | 1.7 |
| 64 | 4,379 | 6.2 / 10.2 ms | 4.6 | 7.2 |
| 128 | 5,386 | 11.4 / 15.2 ms | 6.5 | 9.5 |
| 256 | 5,954 | 15.0 / 27.0 ms | 9.4 | 13.7 |
| 512 | 4,833 | 28.4 / 92.8 ms | 11.5 | 15.1 |
| 32, `fsync=off` | 12,715 | 0.8 / 1.3 ms | 10.6 | 15.8 |

A claim costs the same with 100,000 and 1,000,000 runs queued (mean 1.4 and 1.3 ms with
`fsync=on`).

## Workers running no-op runs

| Workers × 8 slots | Runs a second | Statements per run | Postgres cores | Machine cores busy |
| --- | --- | --- | --- | --- |
| 1 | 371 | 9.0 | 0.8 | 5.5 |
| 2 | 501 | 9.0 | 1.1 | 7.5 |
| 4 | 811 | 9.0 | 1.9 | 14.4 |
| 8 | 697 | 9.3 | 3.3 | 16.0 |
| 4, `fsync=off` | 1,077 | 9.1 | 2.5 | 16.0 |

## Busy and idle slots

| What | Database load |
| --- | --- |
| A busy slot, its run held for 90 s (16 and 64 workers × 8 slots) | 0.28–0.70 statements a second per slot, about 0.01–0.02 ms of statement time |
| An idle slot polling (64 to 2,048 slots) | 1 claim a second, about 0.011 ms of statement time; 2,048 idle slots use 2.3% of one core |
| Connections | At most 42 per process (an engine pool of `8 + slots / 2`, at most 40, and 2 for heartbeats): 2,048 idle slots in processes of 64 held 1,313 backends. Before the fix of the same day, about one per slot: 2,176 |
| An idle slot's spare child | 1 thread and about 12 MiB; the worker adds a thread per child. Before the fix of the same day: 17 threads, one per core plus one |

Before that fix, at 2,048 idle slots some workers stopped because the system refused them a new
thread (`EAGAIN`). The session that measured this was capped at 75,402 processes and threads, which
is the likely cause. After it, 2,048 idle slots ran without errors.

## Schedules

Registering is one statement for every schedule, and one firing call fires batch after batch of 50
until a batch comes back short. Before (one statement per schedule, one batch per `poll`) and after:

| Schedules | Registering (every 60 s), before → after | Firing every one at once, before → after | A call with nothing due, after |
| --- | --- | --- | --- |
| 10 | 56 ms → 6 ms | 13 ms in 1 poll → 10 ms | 0.4 ms |
| 100 | 389 ms → 7 ms | 56 ms over 3 polls → 61 ms | 0.3 ms |
| 1,000 | 4.7 s → 13 ms | 0.6 s over 21 polls → 0.5 s | 0.8 ms |
| 10,000 | 39.5 s → 74 ms | 12.5 s over 318 polls → 6.5 s | 7.6 ms |

"Over n polls" means the last schedule started about n seconds late with the default 1 s poll;
after the fix, every due schedule fires in the first poll. Reading a batch's overrides and pauses
once, and creating each run and its chain in one statement
([decision 135](decisions.md#135-a-runs-lifecycle-runs-fewer-statements)), took firing 10,000
from 7.4 s to 6.4 s and 1,000 from 622 to 504 ms, measured one after the other on 2026-12-03.
Finding each schedule's next occurrence by division instead of making its whole day
([decision 138](decisions.md#138-a-schedules-next-occurrence-is-found-without-making-its-whole-day))
took them from 6.6 to 4.3 s and from 515 to 297 ms, measured back to back later that day.

## A run on its own child

`measure::throughput_and_one_run_start_to_end` (test settings, poll 200 ms), before and after the
spare child began waiting on one thread:

| What | Before | After |
| --- | --- | --- |
| 2,000 no-op runs on 8 slots | 9.7 s | 6.9 s |
| One run, start to end | mean 227 ms, p95 407 ms | mean 208 ms, p95 217 ms |

Building the multi-thread runtime when the run arrives adds no measurable time.

## What the numbers say

- **The database is not the limit for running runs.** A no-op run costs 6 statements and about
  0.5 ms of statement time, counted on 2026-12-03 for runs started as a product starts them
  (`measure::statements_of_runs_and_chain_actions`; 8 statements and 0.58 ms before
  [decisions 133 to 137](decisions.md#135-a-runs-lifecycle-runs-fewer-statements), 9 before a
  run's ending became one statement). The table above is from 2026-11-30: its runs are seeded
  with an input hash that preparing does not compute, so each still stores what preparing
  found, and its counts include idle claims. One durable Postgres on a laptop claims and ends about 6,000 runs a
  second (12,700 without `fsync`) while sharing its cores with the clients. Workers running real
  children ran out of CPU at 4–8 workers on this machine while Postgres used 2–3 cores, so worker
  machines, not the database, bound short runs.
- **Polling costs nearly nothing.** An idle slot's claim takes about 0.011 ms of database time a
  second. Even 2,048 idle slots use 2.3% of one core. LISTEN/NOTIFY would only lower start
  latency, not load.
- **Connections no longer grow with slots past 64 per process.** The pool keeps every connection
  it opens while slots poll, so it held about one per slot until it was capped. A process now holds
  at most 42; 1,000 slots in processes of 64 need about 700. Smaller processes still hold up to
  `10 + slots / 2`, so fewer, larger workers use fewer connections. In an interleaved comparison
  2,000 short runs took 3.2–3.4 s with the capped pool and 3.2–3.6 s with the old one.
- **An idle slot costs about 12 MiB on its machine,** for its spare child, and one thread.
- **Schedules were the first limit, and are fixed.** Registering 10,000 schedules took 39.5 s of
  every minute, and 10,000 due at once started up to about 5 minutes late. Both now finish in
  seconds or less: 74 ms to register, 4.3 s to fire all 10,000. Each scheduler added shares the
  firing.
- **Beyond about 256 claimers at once**, claims wait on each other (p95 from 27 to 93 ms). Real
  slots claim once per run, so this needs thousands of runs a second, which the worker machines
  reach first.

## What was not measured

- **Several machines over a network.** Workers, children and Postgres shared one laptop, so short
  runs hit its CPU at 4–8 workers. Separate worker machines move that limit. At 1 ms per round
  trip, a run's 6 statements would add about 6 ms each; the database's capacity is unchanged.
- **Several schedulers at once.** They share due schedules through row locks that skip each
  other's rows; the schedule ladder used one scheduler.
- **Several queues.** Every ladder used one queue.
- **Pool exhaustion when many runs of one chain end at once,** and heartbeats when connections
  hang on a failed network. Both are judged unlikely to matter: a chain's lock is held for one
  short transaction, and on a failed network the engine pool hangs alike.

To confirm the first, run the worker ladder from two or three machines against one shared
Postgres.

## Not done, and when to do it

- **One claimer per queue.** A task per queue in each worker would claim up to as many runs as it
  has free slots in one statement and hand them out, so idle polling would cost one query per queue
  a second instead of one per slot. It is left out because idle polling measured about 2% of one
  core at 2,048 idle slots, while the change would touch the hand-off every run goes through. Build
  it when idle claims become a visible share of a deployment's database load; until then, a longer
  `poll` lowers that load without code.
