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

Measured on 2026-12-03 in one setup, on one laptop (16 cores, 61 GB, NVMe disk), with Postgres on
the same machine over TCP, after the run lifecycle changes of decisions 133 to 137. The sweep row
comes from a later run that day, after a fix to the give-up read, and the 2,000-run row from runs
interleaved with the code before those changes. The watch pass, `/jobs` and `/schedules` rows come
from a run later that day, after
[decision 138](decisions.md#138-a-schedules-next-occurrence-is-found-without-making-its-whole-day). The pruning and delivery rows come from runs later that day, after
[decisions 139](decisions.md#139-pruning-reads-every-jobs-age-rule-in-one-statement) and
[140](decisions.md#140-deliveries-wait-in-narrow-tables-of-their-own). A production database adds a network round trip
to every statement (multiply it by the statements column) and is usually on slower storage than a
laptop's NVMe, so writes cost more there; the shape of the results is what carries over.

Not measured, an estimate: on a managed Postgres such as RDS with gp3 storage, a commit's flush
usually takes a few milliseconds rather than this laptop's 1 to 4, and more with a standby in
another zone. Each claim, heartbeat and run ending is one commit, so those rows grow by that much
each; the reads, the sweeps and the API lists do not commit and change only by the round trips.

The API measurements read 30 days of history at 50,000 runs a day (1,500,000 runs over the test
product's 184 jobs), the sizing target of the design. Each timed call follows 5 warm-up calls;
calls are spaced 60 ms apart to stay under the API's rate limit, outside the timed call.

| What | Mean | p50 / p95 / p99 | Samples | Statements |
| --- | --- | --- | --- | --- |
| Claiming a run, 100,000 queued in one queue | 1.25 ms | 1.17 / 1.77 / 2.35 ms | 500 | 1 |
| Claiming a run with 200,000 runs of a paused job and of a job the worker does not serve ahead of it | 1.26 ms | 1.19 / 1.67 / 2.32 ms | 500 | 1 |
| The same, with 10,000 runs waiting for a turn also ahead | 7.09 ms | 6.77 / 9.14 / 10.5 ms | 200 | 1 |
| A heartbeat of a running run | 1.05 ms | 1.02 / 1.34 / 1.56 ms | 500 | 1 |
| A no-op run on one slot, from its claim to its ending: statement time | 0.51 ms | | 200 | 6 |
| A chain of four runs (`echo`, two children, and a join of those two): statement time | 2.7 ms | | 100 | 38 |
| 2,000 queued no-op runs on one worker with 8 slots, a child each | 3.44 to 5.04 s, 397 to 582 runs a second | | 2 | |
| One run alone, from the request to its end, on its own child | 220 ms | 208 / 408 / 408 ms | 20 | |
| One pruning pass over 60,000 chains past their retention | 2.3 to 2.9 s | | 2 | |
| A pruning pass with almost nothing to remove, over the 1,500,000 runs of 184 jobs | 417 ms | 406 / 474 / 474 ms | 5 | 24 |
| Delivering a finished run to `on_event`: statement time, and 250 to 450 bytes of WAL | 0.04 ms | | 2,000 | 1.1 |
| A finished run without `on_event` adds no delivery row, so delivery writes nothing | 0 ms | | 2,000 | 0 |
| A reaper sweep, 300,000 runs queued two hours ago and 64 running | 1.49 ms | 1.45 / 2.17 / 2.43 ms | 50 | 6 |
| A watch pass, the same runs | 2.25 ms | 2.08 / 3.82 / 4.97 ms | 50 | 3 |
| `POST /runs/{id}/cancel`, a queued run | 11.2 ms | 11.2 / 14.8 / 16.9 ms | 100 | 8 |
| `POST /chains/{id}/cancel`, a chain with one queued run | 9.88 ms | 9.50 / 12.7 / 14.7 ms | 100 | 9 |
| `POST /runs/{id}/retry`, a failed run | 10.2 ms | 9.90 / 12.1 / 13.6 ms | 100 | 8 |
| `GET /runs`, a page of 100 queued runs | 2.98 ms | 2.81 / 4.33 / 5.43 ms | 200 | 5 |
| `GET /runs`, the 100 newest finished runs | 2.61 ms | 2.37 / 4.64 / 6.20 ms | 200 | 3 |
| `GET /runs`, one job's 100 newest runs | 6.04 ms | 5.32 / 9.42 / 12.8 ms | 200 | 3 |
| `GET /runs`, the 100 newest failed runs | 1.78 ms | 1.67 / 2.66 / 4.42 ms | 200 | 1 |
| `GET /jobs`, 184 jobs | 22.2 ms | 21.2 / 27.0 / 31.7 ms | 200 | 5 |
| `GET /queues`, 3 queues | 2.54 ms | 2.29 / 4.70 / 6.08 ms | 200 | 5 |
| `GET /queues`, 100,000 queued runs in one queue (no history) | 82.1 ms | 80.8 / 93.7 / 100 ms | 200 | 8 |
| `GET /schedules`, 100 schedules, every tenth paused (no history) | 2.36 ms | 2.22 / 3.61 / 4.06 ms | 200 | 3 |
| `GET /schedules`, 1,000 schedules | 8.10 ms | 7.94 / 11.2 / 14.1 ms | 200 | 3 |
| `GET /calendar` for today, 10 schedules every minute, with today's runs | 40.3 ms | 39.7 / 45.5 / 49.5 ms | 200 | 4 |
| `GET /calendar` for today, 100 schedules every minute (144,000 entries), with today's runs | 536 ms | 537 / 554 / 569 ms | 50 | 4 |
| `GET /report`, 7 days | 382 ms | 383 / 392 / 406 ms | 50 | 3 |
| `GET /report`, 30 days | 1.72 s | 1.86 / 1.94 / 1.96 s | 50 | 3 |

The statement counts of the claims, the heartbeat, the calendar at 100 schedules and the report
are read from the code; the others are counted. A run's and a chain's are counted per statement
over every run (`measure::statements_of_runs_and_chain_actions`), without the worker's idle claims
and its start-up pruning pass, and their time is Postgres's own statement time, without round
trips or waits for the disk. The API actions' counts include the request's own reads and writes
(its token, its audit row). A call over about 100 ms overlaps the scheduler's
own statements, which the count cannot tell apart.
The raw output is kept with the plans that made this table.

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
  the test product, 1 s by default); a run that just misses one waits for the next, which is the
  417 ms at the 95th percentile. Throughput, not latency, is what the slots give.
- **Short runs back to back are bound by child start-up and commits**: 2,000 no-op runs on 8 slots
  ran at 397 to 583 a second in four runs on 2026-12-03, two before and two after decision 135,
  as the laptop's flush time varied, with no difference between the two codes; 580 in a debug
  build with data in memory. A product with a heavy start-up
  (large dependencies, connections made eagerly) pays it on every run; measure its own binary for
  frequent short jobs ([decision 91](decisions.md#91-one-child-per-run)).
- **Pruning keeps up, with room.** On disk it removed 60,000 chains in 2.3 to 2.9 s, about 20,000
  a second; a pass may run for five minutes an hour. A pass with nothing to remove reads the
  chains once for every job's age rule: 0.42 s over 1,500,000 runs of 184 jobs, against 15.3 s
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
- **Lists read a page, whatever the history.** `/runs` stays at a few milliseconds over 1,500,000
  runs. `/schedules` is three statements whatever the count. Showing each schedule's real next
  occurrence ([decision 121](decisions.md#121-the-lists-show-a-schedules-real-next-occurrence))
  took it from 1.4 and 3.9 ms for 100 and 1,000 schedules (2026-12-01) to 12 and 102 ms: each
  schedule made every occurrence of two days to find one, 2,880 for an every-minute schedule.
  Finding the first one by division
  ([decision 138](decisions.md#138-a-schedules-next-occurrence-is-found-without-making-its-whole-day))
  brought it to 2.4 and 8.1 ms; working out the next occurrences of those 1,000 schedules now takes
  0.35 ms, against 78 ms before, in a release build. `/jobs` reads each job's last run and expected
  duration, about 0.1 ms a job, and the waits of the jobs with `expect_success_every` in one
  statement.
- **The calendar and the report grow with the data they summarise.** The calendar builds and
  sends every entry of the day: 100 every-minute schedules are 144,000 entries and about half a
  second. The report groups each day's runs of every job with percentiles: about 0.4 s for 7 days
  and 1.6 s for 30 at the sizing target, once per page view. Sorting the runs by job and day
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
- **An index on chains by first job and start time did not help pruning** (12.7 s with it against
  9 s without, measured 2026-11-23), so it was not added. Pruning now reads the chains in one scan
  per batch for every job.

Earlier changes cut the statements of the lists, measured as they were made: `/runs` from 601 to 5
for a page of 100, `/schedules` from 2,008 to 2 for 1,000 schedules, `/calendar` from 414 to 4 for
100 schedules, `/jobs` from 581 to 5 and `/queues` from 13 to 5. The run lifecycle changes of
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
