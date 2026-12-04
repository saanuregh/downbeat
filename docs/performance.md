# Performance

What the engine's hot paths cost, measured against a real Postgres. The measurement is
[`tests/e2e/tests/measure.rs`](../tests/e2e/tests/measure.rs); run it alone, printing the numbers, with:

```sh
mise run measure
```

It runs a release build against Postgres 18 in a podman container with its data on disk,
`fsync=on` and `pg_stat_statements` loaded, so every commit waits for its flush and each API call's
statements are counted.

## Results

Measured on 2026-12-04 in one run of `mise run measure` (commit e3076f5), on one laptop (16 cores,
61 GB, NVMe disk), with Postgres on the same machine over TCP, every API row through the RPC. A
production database adds a network round trip to every statement (multiply it by the statements
column) and is usually on slower storage than a laptop's NVMe, so writes cost more there; the
shape of the results is what carries over.

Not measured, an estimate: on a managed Postgres such as RDS with gp3 storage, a commit's flush
usually takes a few milliseconds rather than this laptop's 1 to 4, and more with a standby in
another zone. Each claim, heartbeat and run ending is one commit, so those rows grow by that much
each; the reads, the sweeps and the API lists do not commit and change only by the round trips.

The API measurements read 30 days of history at 50,000 runs a day (1,500,000 runs over the test
product's 200 jobs), the sizing target of the design. Each timed call follows 5 warm-up calls.

| What | Mean | p50 / p95 / p99 | Samples | Statements |
| --- | --- | --- | --- | --- |
| Claiming a run, 100,000 queued in one queue | | 1.06 ms | 1.03 / 1.20 / 1.50 ms | 500 | 1 |
| Claiming a run with 200,000 runs of a paused job and of a job the worker does not serve ahead of it | | 1.14 ms | 1.12 / 1.29 / 2.02 ms | 500 | 1 |
| The same, with 10,000 runs waiting for a turn also ahead | | 6.38 ms | 6.22 / 7.26 / 8.88 ms | 200 | 1 |
| A heartbeat of a running run | | 0.96 ms | 0.95 / 1.05 / 1.27 ms | 500 | 1 |
| A no-op run on one slot, from its claim to its ending: statement time | | 0.54 ms | | 200 | 6 |
| A chain of four runs (`echo`, two children, and a join of those two): statement time | | 2.6 ms | | 100 | 38 |
| 2,000 queued no-op runs on one worker with 8 slots, a child each | 3.23 s, 618 runs a second | | 1 | |
| One run alone, from the request to its end, on its own child | | 205 ms | 205 / 209 / 209 ms | 20 | |
| One pruning pass over 60,000 chains past their retention | | 2.6 s | | 1 | |
| A pruning pass with almost nothing to remove, over the 1,500,000 runs of 200 jobs | 283 ms | 279 / 297 / 297 ms | 5 | 24 |
| Delivering a finished run to `on_event`: statement time, and 250 to 450 bytes of WAL | | 0.03 ms | | 2,000 | 1.1 |
| A finished run without `on_event` adds no delivery row, so delivery writes nothing | 0 ms | | 2,000 | 0 |
| A reaper sweep, 300,000 runs queued two hours ago and 64 running | | 0.58 ms | 0.53 / 0.79 / 1.47 ms | 50 | 6 |
| A watch pass, the same runs | | 1.23 ms | 1.07 / 1.75 / 2.75 ms | 50 | 3 |
| `runs.cancel`, a queued run | | 5.14 ms | 5.19 / 5.51 / 8.91 ms | 100 | 7 |
| `chains.cancel`, a chain with one queued run | | 5.25 ms | 5.31 / 5.68 / 7.96 ms | 100 | 8 |
| `runs.retry`, a failed run | | 5.31 ms | 5.26 / 5.99 / 9.09 ms | 100 | 7 |
| `runs.list`, a page of 100 queued runs | | 2.85 ms | 2.75 / 3.44 / 4.71 ms | 200 | 5 |
| `runs.list`, the 100 newest finished runs | | 2.31 ms | 2.32 / 2.61 / 2.82 ms | 200 | 3 |
| `runs.list`, one job's 100 newest runs | | 4.58 ms | 4.48 / 5.51 / 6.15 ms | 200 | 3 |
| `runs.list`, the 100 newest failed runs | | 2.00 ms | 2.03 / 2.24 / 2.35 ms | 200 | 1 |
| `jobs.list`, 200 jobs | 22.1 ms | 21.6 / 25.3 / 34.0 ms | 200 | 5 |
| `queues.list`, 3 queues | | 0.88 ms | 0.83 / 1.28 / 1.35 ms | 200 | 5 |
| `queues.list`, 100,000 queued runs in one queue (no history) | | 69.5 ms | 69.4 / 74.5 / 81.4 ms | 200 | 8 |
| `schedules.list`, 100 schedules, every tenth paused (no history) | | 1.93 ms | 1.85 / 2.43 / 3.49 ms | 200 | 3 |
| `schedules.list`, 1,000 schedules | | 10.3 ms | 10.7 / 11.7 / 13.3 ms | 200 | 3 |
| `calendar.get` for today, 10 schedules every minute, with today's runs and a month of history | 65.4 ms | 64.8 / 69.4 / 78.6 ms | 200 | 4 |
| `calendar.get` for today, 100 schedules every minute (144,000 entries), with today's runs and a month of history | 717 ms | 713 / 754 / 923 ms | 50 | 22 |
| `report.get`, 7 days | | 374 ms | 372 / 390 / 391 ms | 50 | 13 |
| `report.get`, 30 days | | 1.25 s | 1.14 / 1.68 / 1.96 s | 50 | 49 |

The statement counts of the claims and the heartbeat are read from the code; the others are
counted. A run's and a chain's are counted per statement
over every run (`measure::statements_of_runs_and_chain_actions`), without the worker's idle claims
and its start-up pruning pass, and their time is Postgres's own statement time, without round
trips or waits for the disk. The API actions' counts include the request's own reads and writes
(and its audit row). A call over about 100 ms overlaps the scheduler's
own statements, which the count cannot tell apart.
The raw output is kept with the plans that made this table.

### Console pages

Measured on 2026-12-04, same laptop and setup, with `measure::console_pages`: each page over the
same 1,500,000 runs (of 200 jobs, since the test product grew), as a person in `--local` mode
loads it, with 5 warm-up loads and 50 timed ones. A count over about 10 overlaps the scheduler's
own statements.

| Page | Mean | p50 / p95 | Statements |
|---|---|---|---|
| Overview `/` (also its 5-second refresh) | 19.2 ms | 18.4 / 23.8 ms | 16 |
| Jobs `/jobs` | 21.2 ms | 20.8 / 24.5 ms | 5 |
| A job `/jobs/noop` | 1.36 ms | 1.34 / 1.54 ms | 8 |
| A job's start form | 1.19 ms | 1.13 / 1.41 ms | 7 |
| Runs `/runs`, newest | 1.38 ms | 1.31 / 1.70 ms | 3 |
| Runs of one job | 2.56 ms | 2.46 / 3.12 ms | 3 |
| Failed runs | 1.11 ms | 1.03 / 1.66 ms | 1 |
| A run | 0.50 ms | 0.49 / 0.62 ms | 3 |
| A chain | 0.68 ms | 0.60 / 1.03 ms | 5 |
| Pipelines `/pipelines` | 0.65 ms | 0.65 / 0.81 ms | 2 |
| A pipeline | 0.84 ms | 0.82 / 1.05 ms | 2 |
| Queues (also its refresh) | 0.91 ms | 0.88 / 1.03 ms | 6 |
| Calendar, today | 0.87 ms | 0.86 / 1.12 ms | 5 |
| Report, 7 days | 382 ms | 381 / 390 ms | 13 |
| Report, 30 days | 1.33 s | 1.19 / 1.76 s | many |
| Audit, first page | 0.29 ms | 0.27 / 0.49 ms | 1 |

- **Pipelines read only each pipeline's newest chains.** They first numbered every chain of
  every pipeline to keep the newest few: 457 ms and a scan of all 1,500,000 chains. An index on
  `chain (pipeline, started_at DESC)` and one lookup per pipeline made it 0.65 ms.
- **The report is the one slow page**, as `report.get` is above: it counts a month of history on
  every load. It is a page people open, not one that refreshes.

## What the numbers say

- **A claim costs the same with a long queue**, and with the runs of paused jobs, of paused
  queues and of jobs the worker does not serve ahead of it: the claim index holds the job, so the
  claim passes over them inside the index
  ([decision 97](decisions.md#97-the-claim-passes-over-paused-and-unserved-jobs-inside-its-index)).
  Before, 200,000 such runs ahead made each claim take 83 ms.
- **Runs waiting for a turn are still read one by one**, about 0.6 µs each: 10,000 of them ahead
  add about 6 ms to every claim of their queue (94 ms before decision 97, when the paused runs
  were read too). A `one_at_a_time` or `one_per` job that can build a large backlog belongs in a
  queue of its own.
- **Durable commits set the cost of every write.** A claim or a heartbeat is about 1 ms here, with
  each commit flushed to disk; with data in memory, over a Unix socket, they took 0.2 and 0.1 ms.
  An hour-long run's 240 heartbeats cost about a quarter of a second of database time.
- **A single run's latency is the poll interval.** Workers look for work every `poll` (200 ms in
  the test product, 1 s by default); a run that just misses one waits for the next, so one run
  alone takes about 205 ms here. Throughput, not latency, is what the slots give.
- **Short runs back to back are bound by child start-up and commits**: 2,000 no-op runs on 8 slots
  ran at 397 to 583 a second in four runs on 2026-12-03, two before and two after decision 135,
  as the laptop's flush time varied, with no difference between the two codes; 580 in a debug
  build with data in memory. A product with a heavy start-up
  (large dependencies, connections made eagerly) pays it on every run; measure its own binary for
  frequent short jobs ([decision 91](decisions.md#91-one-child-per-run)).
- **Pruning keeps up, with room.** On disk it removed 60,000 chains in 2.3 to 2.9 s, about 20,000
  a second; a pass may run for five minutes an hour. A pass with nothing to remove reads the
  chains once for every job's age rule: 0.28 s over 1,500,000 runs of 200 jobs, against 15.3 s
  and 756 statements when each job had its own statement
  ([decision 139](decisions.md#139-pruning-reads-every-jobs-age-rule-in-one-statement)). Most
  of the old 36 s for 60,000 chains was Postgres compiling each batch's plan (`jit`), which
  pruning now turns off.
- **Delivery writes little.** A finished run waits for `on_event` in a narrow row of its own,
  added by the ending and deleted once delivered, so the history row is written once. Delivering
  a run wrote 1,190 to 1,430 bytes of WAL when it rewrote the history row twice, 30 to 35% of a
  delivered run's WAL; now 250 to 450, and a delivered run's whole WAL is about 21% less
  ([decision 140](decisions.md#140-deliveries-wait-in-narrow-tables-of-their-own)). Statement
  time per run stayed about 0.6 ms: the ending's added row costs about what delivery saved.
- **Lists read a page, whatever the history.** `runs.list` stays at a few milliseconds over 1,500,000
  runs. `schedules.list` is three statements whatever the count. Showing each schedule's real next
  occurrence ([decision 121](decisions.md#121-the-lists-show-a-schedules-real-next-occurrence))
  took it from 1.4 and 3.9 ms for 100 and 1,000 schedules (2026-12-01) to 12 and 102 ms: each
  schedule made every occurrence of two days to find one, 2,880 for an every-minute schedule.
  Finding the first one by division
  ([decision 138](decisions.md#138-a-schedules-next-occurrence-is-found-without-making-its-whole-day))
  brought it to 2.4 and 8.1 ms; working out the next occurrences of those 1,000 schedules now takes
  0.35 ms, against 78 ms before, in a release build. `jobs.list` reads each job's last run and expected
  duration, about 0.1 ms a job, and the waits of the jobs with `expect_success_every` in one
  statement.
- **The calendar and the report grow with the data they summarise.** The calendar builds and
  sends every entry of the day: 100 every-minute schedules are 144,000 entries and about 0.7 s
  with a month of history in the tables. The report groups each day's runs of every job with percentiles: about 0.4 s for 7 days
  and 1.25 s for 30 at the sizing target, once per page view. Sorting the runs by job and day
  takes most of it; one percentile sort instead of two, or more memory for the sort, did not help,
  and keeping finished days was not worth a second copy of the history
  ([decision 99](decisions.md#99-the-report-is-read-from-the-history-on-each-request)).
- **The reaper and the watch read only what they may act on.** Every process with a role sweeps
  every five seconds; over a backlog of 300,000 runs two hours old, a sweep took 554 ms and a watch
  pass 47 ms when each duty read the whole queue, and 1.9 ms and 13 ms with the indexes of
  [decision 98](decisions.md#98-the-reapers-sweeps-read-only-the-runs-they-may-act-on). The
  watch's 13 ms was one statement per running run for its job's expected duration (66 statements
  with 64 running); read for all of them at once, a watch pass is 1.8 ms and 3 statements,
  measured later the same day. It is 3 statements with the test product's two jobs with
  `expect_success_every`: one read for the running runs, one for their expected durations, and
  one for every watched job (decision 138; it was one per watched job). The indexes' extra write when a run is queued or claimed did not
  show: claims, heartbeats and 2,000 runs on 8 slots (550 a second) measured the same with and
  without them, within a run-to-run spread of 1 to 4 ms per durable commit on this laptop.
- **The RPC's actions cost half what REST's did.** `runs.cancel`, `chains.cancel` and
  `runs.retry` take about 5 ms and one statement fewer than through the REST API on 2026-12-03
  (10 to 11 ms), which also checked a signed token on every call
  ([decision 156](decisions.md#156-the-api-is-json-rpc-with-bearer-keys-supersedes-15-20-75-amends-17)).
- **An index on chains by first job and start time did not help pruning** (12.7 s with it against
  9 s without, measured 2026-11-23), so it was not added. Pruning now reads the chains in one scan
  per batch for every job.

Earlier changes cut the statements of the lists, measured as they were made: `runs.list` from 601 to 5
for a page of 100, `schedules.list` from 2,008 to 2 for 1,000 schedules, `calendar.get` from 414 to 4 for
100 schedules, `jobs.list` from 581 to 5 and `queues.list` from 13 to 5. The run lifecycle changes of
2026-12-03 ([decisions 133](decisions.md#133-the-chain-lock-is-the-chain-rows-lock) to 137)
cut a no-op run from 8 statements and 0.58 ms of statement time to 6 and 0.51 ms, a chain of four
runs from 55 statements and 2.83 ms to 38 and 2.7 ms, a run's cancel from 9 to 8 statements, a
chain's from 11 to 9 and a retry from 9 to 8; firing 10,000 due schedules at once went from 7.4 s
to 6.4 s, and 1,000 from 622 to 504 ms (`measure_at_scale::firing_many_schedules`, one
scheduler). Finding each schedule's next occurrence by division (decision 138) took the same
10,000 from 6.6 to 4.3 s and 1,000 from 515 to 297 ms, measured back to back on 2026-12-03.

## At scale

How the engine behaves with many workers, slots, queued runs and schedules is in
[Scale](scale.md).
