# Scale

How downbeat behaves as workers, slots, queued runs and schedules grow, measured against a real
Postgres, and the limits found. The cost of single hot paths is in [Performance](performance.md).

[`tests/e2e/tests/measure_at_scale.rs`](../tests/e2e/tests/measure_at_scale.rs) climbs six ladders
until throughput stops growing. Run it with:

```sh
mise run measure-scale
```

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
| Connections | About one per slot, plus four per process: 2,048 idle slots held 2,179 backends |
| An idle slot's spare child | 17 threads (one per core, plus one) and about 12 MiB; the worker adds a thread per child |

At 2,048 idle slots some workers stopped because the system refused them a new thread
(`EAGAIN`). The session that measured this was capped at 75,402 processes and threads, which is the
likely cause; a worker machine has its own such limit.

## Schedules

| Schedules | Registering (every 60 s) | Firing every one at once | A pass with nothing due |
| --- | --- | --- | --- |
| 10 | 56 ms | 13 ms, 1 pass | 0.5 ms |
| 100 | 389 ms | 56 ms, 3 passes | 0.8 ms |
| 1,000 | 4.7 s | 0.6 s, 21 passes | 1.5 ms |
| 10,000 | 39.5 s | 12.5 s, 318 passes | 11.7 ms |

## What the numbers say

- **The database is not the limit for running runs.** A no-op run costs 9 statements and about
  0.7 ms of statement time. One durable Postgres on a laptop claims and ends about 6,000 runs a
  second (12,700 without `fsync`) while sharing its cores with the clients. Workers running real
  children ran out of CPU at 4–8 workers on this machine while Postgres used 2–3 cores, so worker
  machines, not the database, bound short runs.
- **Polling costs nearly nothing.** An idle slot's claim takes about 0.011 ms of database time a
  second. Even 2,048 idle slots use 2.3% of one core. LISTEN/NOTIFY would only lower start
  latency, not load.
- **Connections grow with slots.** Each slot keeps about one connection open, so 1,000 slots need
  about 1,100 connections, more than many managed Postgres instances allow.
- **An idle slot is not free on its machine.** Its spare child holds a thread per core and about
  12 MiB.
- **Schedules are the first limit.** Registering is one statement per schedule, about 4 ms each
  with durable commits, every 60 s: past about 15,000 schedules it cannot finish within the
  minute, and past about 150,000 it would take longer than the ten minutes after which a schedule
  counts as gone and starts again from now. Firing takes at most 50 schedules a pass and one pass
  a `poll`: 1,000 schedules due at the same minute took 21 passes, so the last starts about 21 s
  late with the default 1 s poll, and 10,000 took 318 passes, about 5 minutes. Each scheduler
  added shares the firing.
- **Beyond about 256 claimers at once**, claims wait on each other (p95 from 27 to 93 ms). Real
  slots claim once per run, so this needs thousands of runs a second, which the worker machines
  reach first.

## Issues found

| Issue | Where | Effect |
| --- | --- | --- |
| Registering schedules takes one statement per schedule, every 60 s | `scheduler/fire.rs` `register` | Past about 15,000 schedules it cannot finish within the minute; past about 150,000, schedules count as gone and restart from now |
| Firing takes 50 schedules a pass and one pass a `poll` | `scheduler/fire.rs` `fire_due` | Schedules due at the same time start late: about 21 s for 1,000, about 5 minutes for 10,000 |
| A spare child starts a thread per core | the child's runtime | An idle slot holds 17 threads and about 12 MiB here, more on bigger machines |
| A worker panics when the system refuses a thread | `worker/process.rs` `Process::spawn` | A worker stops instead of giving its run back |
| Connections grow with slots | `cli.rs` pool of `4 + 2 × slots` | About one connection per slot; 1,000 slots need about 1,100 |
