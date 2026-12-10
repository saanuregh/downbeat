# Performance

For contributors changing the engine, and for operators sizing a deployment. It gives what the
engine's hot paths cost and how the engine behaves as workers, slots, queued runs and schedules
grow, each measured against a real Postgres, with the commands that measure them again. How to size
a deployment is in [Sizing](../run/sizing.md).

## Measuring

| Command | Measures | Source |
| --- | --- | --- |
| `mise run measure` | The hot paths, the API calls and the console pages | [`tests/e2e/tests/measure.rs`](../../tests/e2e/tests/measure.rs) and its `measure/` folder |
| `mise run measure-scale` | Throughput and load as the engine grows, in ladders that double their load until throughput stops growing | [`tests/e2e/tests/measure_at_scale.rs`](../../tests/e2e/tests/measure_at_scale.rs) |

```sh
mise run measure
mise run measure-scale
```

- Both run a release build of the end-to-end tests marked ignored, one at a time, printing the
  numbers, against Postgres in a podman container with `fsync=on` and `pg_stat_statements` loaded,
  so each step's statements are counted.
- `measure` keeps the database's data on disk, so every commit waits for its flush.
- `measure-scale` keeps the data in memory, so a commit costs no disk flush even with `fsync=on`,
  and allows thousands of connections. Compare its numbers with the `fsync=off` rows below.
  With `MEASURE_SCALE_QUICK` set, each ladder runs its first step only, to check that the
  measurements work.
- Each timed call follows 5 warm-up calls. The API measurements read 30 days of history at 50,000
  runs a day (1,500,000 runs over the test product's 213 tasks), the sizing target of the design.
- A statement count is counted per statement over every run, without the worker's idle claims and
  its start-up pruning pass; the claim's and the heartbeat's are read from the code. Statement
  time is Postgres's own, without round trips or waits for the disk. An API call's count includes
  its own reads and writes (and its audit row). A call over about 100 ms overlaps the server's own
  statements, which the count cannot tell apart.

## Hot paths

Measured on 2026-12-09 with `mise run measure` at commit 7d90cee, on one laptop (16 cores, 61 GB,
NVMe disk, the `performance` power profile), with Postgres 18 on the same machine over TCP, every
API row through the API.

| What | Mean | p50 / p95 / p99 | Samples | Statements |
| --- | --- | --- | --- | --- |
| Claiming a run, 100,000 queued in one queue | 1.23 ms | 1.17 / 1.65 / 2.44 ms | 500 | 1 |
| Claiming a run with 200,000 runs of a paused task and of a task the worker does not serve ahead of it | 1.27 ms | 1.23 / 1.62 / 1.97 ms | 500 | 1 |
| The same, with 10,000 runs waiting for a turn also ahead | 8.20 ms | 8.09 / 10.5 / 11.5 ms | 200 | 1 |
| A heartbeat of a running run | 1.10 ms | 1.03 / 1.37 / 2.43 ms | 500 | 1 |
| A no-op run on one slot, from its claim to its ending: statement time | 0.65 ms | | 200 | 6 |
| A chain of four runs (`echo`, two children, and a join of those two): statement time | 3.3 ms | | 100 | 38 |
| 2,000 queued no-op runs on one worker with 8 slots, a child each | 9.50 s, 211 runs a second | | 1 | |
| One run alone, from the request to its end, on its own child | 218 ms | 207 / 407 / 407 ms | 20 | |
| One pruning pass over 60,000 chains past their retention | 3.1 s | | 1 | |
| A pruning pass with almost nothing to remove, over the 1,500,000 runs of 213 tasks | 386 ms | 356 / 561 / 561 ms | 5 | 23 |
| Delivering a finished run to `on_event`: statement time, and about 250 bytes of WAL | 0.04 ms | | 2,000 | 1.1 |
| A finished run without `on_event` adds no delivery row, so delivery writes nothing | 0 ms | | 2,000 | 0 |
| A reaper sweep, 300,000 runs queued two hours ago and 64 running | 0.53 ms | 0.46 / 0.88 / 1.10 ms | 50 | 5 |
| A watch pass, the same runs | 1.14 ms | 1.01 / 2.40 / 2.72 ms | 50 | 1 |
| `runs.cancel`, a queued run | 4.53 ms | 4.38 / 6.23 / 7.54 ms | 100 | 7 |
| `chains.cancel`, a chain with one queued run | 4.16 ms | 3.69 / 6.30 / 6.85 ms | 100 | 8 |
| `runs.retry`, a failed run | 4.10 ms | 3.61 / 5.73 / 6.46 ms | 100 | 7 |
| `runs.list`, a page of 100 queued runs | 2.98 ms | 2.79 / 4.29 / 5.46 ms | 200 | 5 |
| `runs.list`, the 100 newest finished runs | 2.51 ms | 2.28 / 4.23 / 6.35 ms | 200 | 3 |
| `runs.list`, one task's 100 newest runs | 5.91 ms | 5.52 / 10.3 / 12.5 ms | 200 | 3 |
| `runs.list`, the 100 newest failed runs | 2.38 ms | 2.11 / 4.19 / 6.83 ms | 200 | 1 |
| `tasks.list`, 213 tasks | 25.9 ms | 25.1 / 35.3 / 43.5 ms | 200 | 5 |
| `queues.list`, 3 queues | 1.05 ms | 0.91 / 2.09 / 2.82 ms | 200 | 5 |
| `queues.list`, 100,000 queued runs in one queue (no history) | 45.5 ms | 44.8 / 57.3 / 66.6 ms | 200 | 8 |
| `schedules.list`, 100 schedules, every tenth paused (no history) | 1.87 ms | 1.69 / 3.07 / 4.35 ms | 200 | 3 |
| `schedules.list`, 1,000 schedules | 11.2 ms | 10.9 / 16.1 / 17.9 ms | 200 | 3 |
| `calendar.get` for today, 10 schedules every minute, with today's runs and a month of history | 60.3 ms | 59.3 / 73.6 / 79.9 ms | 200 | 4 |
| `calendar.get` for today, 100 schedules every minute (144,000 entries), with today's runs and a month of history | 651 ms | 641 / 772 / 1,028 ms | 50 | 22 |
| `report.get`, 7 days | 479 ms | 479 / 502 / 508 ms | 50 | 23 |
| `report.get`, 30 days | 1.45 s | 1.31 / 2.12 / 2.17 s | 50 | 59 |

The two `report.get` rows were measured on 2026-12-10, on the same laptop and setup, with
`measure::reads_over_a_month_of_history`. Four sittings that day gave 446 to 553 ms for 7 days, so
compare these two rows only within one sitting.

The two rows of runs on children vary most between measurements, because each run starts a
process and each ending waits for the disk: in six alternating measurements on 2026-12-09, the
2,000 runs took 193 to 254 runs a second at both e3076f5 and 7d90cee, and one or two of the 20
single runs missed a poll and took about 410 ms. Compare these rows only within one sitting.

A production database adds a network round trip to every statement (multiply it by the statements
column) and is usually on slower storage than a laptop's NVMe, so writes cost more there; the shape
of the results is what carries over. An estimate, not measured: on a managed Postgres such as RDS
with gp3 storage, a commit's flush usually takes a few milliseconds rather than this laptop's 1 to
4, and more with a standby in another zone. Each claim, heartbeat and run ending is one commit, so
those rows grow by that much each; the reads, the sweeps and the API lists do not commit and change
only by the round trips.

### Console pages

Measured on 2026-12-09, same laptop and setup, with `measure::console_pages`: each page over the
same 1,500,000 runs of 213 tasks, as a person in `DOWNBEAT_LOCAL` mode loads it, with 5 warm-up loads and
50 timed ones. A count over about 10 overlaps the server's own statements.

| Page | Mean | p50 / p95 | Statements |
| --- | --- | --- | --- |
| Overview `/` (also its 5-second refresh) | 22.3 ms | 21.0 / 30.7 ms | 16 |
| Tasks `/tasks` | 23.8 ms | 23.3 / 28.0 ms | 5 |
| A task `/tasks/noop` | 1.90 ms | 1.78 / 2.74 ms | 9 |
| A task's start form | 1.69 ms | 1.67 / 2.53 ms | 8 |
| Runs `/runs`, newest | 2.08 ms | 1.92 / 3.46 ms | 3 |
| Runs of one task | 3.60 ms | 3.33 / 6.24 ms | 3 |
| Failed runs | 1.52 ms | 1.46 / 2.12 ms | 1 |
| A run | 0.76 ms | 0.72 / 1.12 ms | 4 |
| A chain | 0.86 ms | 0.83 / 1.11 ms | 5 |
| Pipelines `/pipelines` | 0.87 ms | 0.81 / 1.29 ms | 2 |
| A pipeline | 1.02 ms | 0.90 / 1.95 ms | 2 |
| Queues (also its refresh) | 1.15 ms | 1.02 / 1.84 ms | 6 |
| Calendar, today | 1.19 ms | 1.10 / 1.96 ms | 5 |
| Report, 7 days | 446 ms | 446 / 463 ms | 23 |
| Report, 30 days | 1.41 s | 1.25 / 2.08 s | 59 |
| Audit, first page | 0.33 ms | 0.31 / 0.50 ms | 1 |

The two Report rows were measured on 2026-12-10, on the same laptop and setup.

### What the hot paths say

- **A claim costs the same with a long queue**, and with the runs of paused tasks, of paused queues
  and of tasks the worker does not serve ahead of it, because the claim index holds the task, so the
  claim passes over them inside the index.
- **Runs waiting for a turn are read one by one**, about 0.7 µs each: 10,000 of them ahead add
  about 7 ms to every claim of their queue. A `one_at_a_time_per` task that can build a
  large backlog belongs in a queue of its own.
- **Durable commits set the cost of every write.** A claim or a heartbeat is about 1 ms here, with
  each commit flushed to disk. An hour-long run's 240 heartbeats cost about a quarter of a second
  of database time.
- **A single run's latency is the poll interval.** Workers look for work every `poll` (200 ms in
  the test product, 1 s by default); a run that just misses one waits for the next, so one run
  alone usually takes about 207 ms here. Throughput, not latency, is what the slots give.
- **Short runs back to back are bound by child start-up and commits**, because every function run
  starts a child of its own, after its claim, and waits for it to build the definition. A product with a heavy start-up (a large state, connections made
  eagerly) pays it on every run that takes it; measure its own binary for frequent short tasks.
- **Pruning keeps up, with room.** It removes about 20,000 chains a second on disk, and a pass may
  run for five minutes an hour. A pass with nothing to remove reads the chains once for every
  task's age rule. Pruning turns off Postgres's `jit`, because compiling each batch's plan cost
  more than the batch.
- **Delivery writes little.** A finished run waits for `on_event` in a narrow row of its own, added
  by the ending and deleted once delivered, so the history row is written once.
- **Lists read a page, whatever the history.** `runs.list` stays at a few milliseconds over
  1,500,000 runs. `schedules.list` is three statements whatever the count; it finds each
  schedule's next occurrence by division rather than by making its whole day. `tasks.list` reads
  each task's last run and expected duration, about 0.1 ms a task, and the waits of the tasks with
  `expect_success_every` in one statement.
- **The calendar and the report grow with the data they summarise.** The calendar builds and sends
  every entry of the day: 100 every-minute schedules are 144,000 entries. The report groups each
  day's runs of every task with percentiles, once per page view; sorting the runs by task and day
  takes most of it. It is a page people open, not one that refreshes.
- **The reaper and the watch read only what they may act on**, through partial indexes, so a
  backlog of 300,000 old runs costs a sweep under a millisecond. The watch reads every watched task
  in one statement.
- **An index on chains by first task and start time does not help pruning** (12.7 s with it against
  9 s without, measured 2026-11-23), so there is none.

## At scale

Measured on 2026-11-30 with `mise run measure-scale` on the same laptop (16 cores, 61 GB): a release
build, Postgres 18 on the same machine over TCP, `fsync=on` unless a row says otherwise, and the
engine's default settings (poll 1 s, heartbeat 15 s, lease 3 min). Workers, children and Postgres
share the 16 cores, so a step that keeps the machine busy says more about the laptop than about
Postgres; each row gives both.

### Claiming and ending runs, without children

Each claimer loops claim, then end as succeeded, on 400,000 queued runs
(`measure_at_scale::concurrent_claimers_without_children`).

| Claimers | Runs a second | Claim p50 / p95 | Postgres cores | Machine cores busy |
| --- | --- | --- | --- | --- |
| 8 | 596 | 7.0 / 8.3 ms | 0.5 | 1.7 |
| 64 | 4,379 | 6.2 / 10.2 ms | 4.6 | 7.2 |
| 128 | 5,386 | 11.4 / 15.2 ms | 6.5 | 9.5 |
| 256 | 5,954 | 15.0 / 27.0 ms | 9.4 | 13.7 |
| 512 | 4,833 | 28.4 / 92.8 ms | 11.5 | 15.1 |
| 32, `fsync=off` | 12,715 | 0.8 / 1.3 ms | 10.6 | 15.8 |

A claim costs the same with 100,000 and 1,000,000 runs queued (mean 1.4 and 1.3 ms with `fsync=on`;
`claim_with_a_million_queued_runs`).

### Workers running no-op runs

`workers_running_short_runs`: each run in a child of its own.

| Workers × 8 slots | Runs a second | Postgres cores | Machine cores busy |
| --- | --- | --- | --- |
| 1 | 371 | 0.8 | 5.5 |
| 2 | 501 | 1.1 | 7.5 |
| 4 | 811 | 1.9 | 14.4 |
| 8 | 697 | 3.3 | 16.0 |
| 4, `fsync=off` | 1,077 | 2.5 | 16.0 |

### Busy and idle slots

| What | Database load |
| --- | --- |
| A busy slot, its run held for 90 s (16 and 64 workers × 8 slots; `workers_holding_long_runs`) | 0.28–0.70 statements a second per slot, about 0.01–0.02 ms of statement time |
| An idle slot polling, 64 to 2,048 slots (`idle_slots_polling`) | 1 claim a second, about 0.011 ms of statement time; 2,048 idle slots use 2.3% of one core |
| Connections | At most 42 per process (an engine pool of `8 + slots / 2`, at most 40, and 2 for heartbeats): 2,048 idle slots in processes of 64 held 1,313 backends |

### Schedules

`firing_many_schedules`, one server. Registering is one statement for every schedule, and one
firing call fires batch after batch of 50 until a batch comes back short, so every due schedule
fires in the first poll.

| Schedules | Registering (every 60 s) | Firing every one at once | A call with nothing due |
| --- | --- | --- | --- |
| 10 | 6 ms | 10 ms | 0.4 ms |
| 100 | 7 ms | 61 ms | 0.3 ms |
| 1,000 | 13 ms | 297 ms (2026-12-03) | 0.8 ms |
| 10,000 | 74 ms | 4.3 s (2026-12-03) | 7.6 ms |

The two firing rows marked 2026-12-03 were measured that day, same laptop and setup; the rest of
the table on 2026-11-30.

### What the scale says

- **Workers need no transport or broker.** Each idle slot claims from Postgres once a `poll`, and
  one statement with `SKIP LOCKED` takes the most urgent run.
- **The database is not the limit for running runs.** A no-op run costs 6 statements and about
  0.5 ms of statement time ([hot paths](#hot-paths)). One durable Postgres on a laptop claims and
  ends about 6,000 runs a second (12,700 without `fsync`) while sharing its cores with the clients.
  Workers running real children ran out of CPU at 4–8 workers on this machine while Postgres used
  2–3 cores, so worker machines, not the database, bound short runs.
- **Polling costs nearly nothing.** Even 2,048 idle slots use 2.3% of one core. LISTEN/NOTIFY would
  only lower start latency, not load.
- **Connections do not grow with slots past 64 per process.** A process holds at most 42; 1,000
  slots in processes of 64 need about 700. Smaller processes hold up to the engine pool's
  `8 + slots / 2` ([`DOWNBEAT_CONNECTIONS`](../reference/environment.md)) plus 2 for heartbeats,
  so fewer, larger workers use fewer connections.
- **An idle slot has no child process.** A slot starts one only for a function run it has claimed.
- **Schedules fire in seconds or less.** 10,000 schedules take 74 ms to register and 4.3 s to fire
  all at once. Each server added shares the firing.
- **Beyond about 256 claimers at once**, claims wait on each other (p95 from 27 to 93 ms). Real
  slots claim once per run, so this needs thousands of runs a second, which the worker machines
  reach first.

### What was not measured

- **Several machines over a network.** Workers, children and Postgres shared one laptop, so short
  runs hit its CPU at 4–8 workers. Separate worker machines move that limit. At 1 ms per round
  trip, a run's 6 statements would add about 6 ms each; the database's capacity is unchanged. To
  measure it, run the worker ladder from two or three machines against one shared Postgres.
- **Several servers at once.** They share due schedules through row locks that skip each other's
  rows; the schedule ladder used one server.
- **Several queues.** Every ladder used one queue.
- **Pool exhaustion when many runs of one chain end at once,** and heartbeats when connections
  hang on a failed network. Both are judged unlikely to matter: a chain's lock is held for one
  short transaction, and on a failed network the engine pool hangs alike.

### Not built, and when to build it

- **One claimer per queue.** A tokio task per queue in each worker would claim up to as many runs as it
  has free slots in one statement and hand them out, so idle polling would cost one query per queue
  a second instead of one per slot. It is left out because idle polling costs about 2% of one core
  at 2,048 idle slots, while the change would touch the hand-off every run goes through. Build it
  when idle claims become a visible share of a deployment's database load; until then, a longer
  `poll` lowers that load without code.
