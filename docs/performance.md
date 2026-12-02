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

Measured on 2026-12-01 in one setup, on one laptop (16 cores, 61 GB, NVMe disk), with Postgres on
the same machine over TCP; the API rows come from a second run that afternoon, after the calls
were spaced under the rate limit, and the sweep and watch rows from two later runs, after the
changes they measure. The sweep row was measured again on 2026-12-02, after used tokens moved to
the hourly prune and the queued-cancel duty went (decisions 114 and 117). A production database adds a network round trip to every statement
(multiply it by the statements column) and is usually on slower storage than a laptop's NVMe, so
writes cost more there; the shape of the results is what carries over.

Not measured, an estimate: on a managed Postgres such as RDS with gp3 storage, a commit's flush
usually takes a few milliseconds rather than this laptop's 1 to 4, and more with a standby in
another zone. Each claim, heartbeat and run ending is one commit, so those rows grow by that much
each; the reads, the sweeps and the API lists do not commit and change only by the round trips.

The API measurements read 30 days of history at 50,000 runs a day (1,500,000 runs over the test
product's 145 jobs), the sizing target of the design. Each timed call follows 5 warm-up calls;
calls are spaced 60 ms apart to stay under the API's rate limit, outside the timed call.

| What | Mean | p50 / p95 / p99 | Samples | Statements |
| --- | --- | --- | --- | --- |
| Claiming a run, 100,000 queued in one queue | 1.13 ms | 1.07 / 1.43 / 1.81 ms | 500 | 1 |
| Claiming a run with 200,000 runs of a paused job and of a job the worker does not serve ahead of it | 1.26 ms | 1.19 / 1.64 / 2.75 ms | 500 | 1 |
| The same, with 10,000 runs waiting for a turn also ahead | 7.55 ms | 7.19 / 9.45 / 13.7 ms | 200 | 1 |
| A heartbeat of a running run | 1.03 ms | 0.98 / 1.24 / 1.76 ms | 500 | 1 |
| 2,000 queued no-op runs on one worker with 8 slots, a child each | 5.85 s, 342 runs a second | | 1 | |
| One run alone, from the request to its end, on its own child | 227 ms | 206 / 417 / 417 ms | 20 | |
| One pruning pass over 60,000 chains past their retention | 31.0 s | | 1 | |
| A reaper sweep, 300,000 runs queued two hours ago and 64 running | 1.27 ms | 1.14 / 1.80 / 3.04 ms | 50 | 6 |
| A watch pass, the same runs | 1.79 ms | 1.63 / 2.33 / 5.82 ms | 50 | 3 |
| `GET /runs`, a page of 100 queued runs | 2.88 ms | 2.74 / 4.23 / 5.39 ms | 200 | 5 |
| `GET /runs`, the 100 newest finished runs | 2.23 ms | 2.06 / 3.40 / 6.86 ms | 200 | 3 |
| `GET /runs`, one job's 100 newest runs | 4.66 ms | 4.34 / 6.66 / 8.93 ms | 200 | 3 |
| `GET /runs`, the 100 newest failed runs | 1.66 ms | 1.61 / 2.11 / 3.50 ms | 200 | 1 |
| `GET /jobs`, 145 jobs | 16.3 ms | 16.0 / 19.5 / 25.1 ms | 200 | 5 |
| `GET /queues`, 3 queues | 1.85 ms | 1.72 / 2.68 / 3.49 ms | 200 | 5 |
| `GET /queues`, 100,000 queued runs in one queue (no history) | 51.8 ms | 50.7 / 57.9 / 84.7 ms | 200 | 8 |
| `GET /schedules`, 100 schedules, every tenth paused (no history) | 1.39 ms | 1.31 / 1.91 / 2.90 ms | 200 | 2 |
| `GET /schedules`, 1,000 schedules | 3.85 ms | 3.72 / 5.05 / 6.37 ms | 200 | 2 |
| `GET /calendar` for today, 10 schedules every minute, with today's runs | 45.5 ms | 44.2 / 55.4 / 60.4 ms | 200 | 4 |
| `GET /calendar` for today, 100 schedules every minute (144,000 entries), with today's runs | 562 ms | 560 / 597 / 628 ms | 50 | 4 |
| `GET /report`, 7 days | 383 ms | 381 / 403 / 406 ms | 50 | 3 |
| `GET /report`, 30 days | 1.64 s | 1.79 / 1.83 / 1.85 s | 50 | 3 |

The statement counts of the claims, the heartbeat, the calendar at 100 schedules and the report
are read from the code; the others are counted. A call over about 100 ms overlaps the scheduler's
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
  ran at 342 a second in the table's run and 550 in two later runs the same day, as the laptop's
  flush time varied; 580 in a debug build with data in memory. A product with a heavy start-up
  (large dependencies, connections made eagerly) pays it on every run; measure its own binary for
  frequent short jobs ([decision 91](decisions.md#91-one-child-per-run)).
- **Pruning keeps up, with room.** On disk it removed about 1,900 chains a second (60,000 in 31 s,
  against 2.4 s with data in memory). At the sizing target of 50,000 runs a day that is under half
  a minute a day; a pass may run for five minutes an hour.
- **Lists read a page, whatever the history.** `/runs` and `/schedules` stay at a few
  milliseconds over 1,500,000 runs or 1,000 schedules. `/jobs` reads each job's last run and
  expected duration, about 0.1 ms a job.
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
  measured later the same day. The indexes' extra write when a run is queued or claimed did not
  show: claims, heartbeats and 2,000 runs on 8 slots (550 a second) measured the same with and
  without them, within a run-to-run spread of 1 to 4 ms per durable commit on this laptop.
- **An index on chains by first job and start time did not help pruning** (12.7 s with it against
  9 s without, measured 2026-11-23), so it was not added.

Earlier changes cut the statements of the lists, measured as they were made: `/runs` from 601 to 5
for a page of 100, `/schedules` from 2,008 to 2 for 1,000 schedules, `/calendar` from 414 to 4 for
100 schedules, `/jobs` from 581 to 5 and `/queues` from 13 to 5.

## At scale

How the engine behaves with many workers, slots, queued runs and schedules is in
[Scale](scale.md).
