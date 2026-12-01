# Performance

What the engine's hot paths cost, measured against a real Postgres. The measurement is
[`tests/e2e/tests/measure.rs`](../tests/e2e/tests/measure.rs); run it alone, printing the numbers, with:

```sh
mise run measure
```

## Results

Measured on 2026-11-20 on one laptop (16 cores), with Postgres 18 on the same machine over a Unix
socket and `fsync=off`. `mise-tasks/test-rust` now runs Postgres in a podman container reached over
TCP, which adds some latency per statement. A production database with durable writes
and a network between it and the workers is slower per statement; the shape of the results is what
carries over.

| What | Result |
| --- | --- |
| Claiming a run, with 100,000 runs queued in one queue | mean 0.23 ms, 95th percentile 0.33 ms (500 claims) |
| A heartbeat of a running run | mean 0.12 ms, 95th percentile 0.16 ms (500 heartbeats) |
| 2,000 queued runs on one worker with 8 slots, a child each | 3.44 s, about 580 runs a second (debug build, local Postgres over TCP, 2026-11-29; 0.81 s when children were reused) |
| One run alone, from the request to its end, on its own child | mean 204 ms, 95th percentile 207 ms (debug build, local Postgres over TCP, 2026-11-29) |
| A `/runs` page of 100 queued runs | mean 3.4 ms, 95th percentile 10.2 ms, 5 statements (release build, 2026-11-23; 31.5 ms and 601 statements before reasons were worked out for the whole page at once) |
| `GET /schedules` (the Job screen's schedule cards), every tenth schedule paused | 100 schedules: mean 0.73 ms, 2 statements; 1,000 schedules: mean 3.3 ms, p95 3.9 ms, 2 statements (release build, local Postgres over TCP, 2026-12-01; 18.8 ms and 204 statements, and 205 ms and 2,008 statements, when each schedule's next time and pause were read on their own) |
| `GET /calendar` for today, every-minute schedules, every tenth paused | 10 schedules: mean 17 ms, 4 statements; 100 schedules (144,000 entries): mean 186 ms, p95 204 ms, 4 statements (release build, local Postgres over TCP, 2026-12-01; 22 ms and 48 statements, and 228 ms and 414 statements, with four statements for each schedule). Most of the remaining time is building the entries |
| `GET /jobs` and `GET /queues`, the test product's 145 jobs and 3 queues | jobs: mean 4.0 ms, p95 5.7 ms, 5 statements; queues: mean 1.2 ms, 5 statements (release build, local Postgres over TCP, 2026-12-01; 65 ms and 581 statements, and 2.1 ms and 13 statements, when each job's and each queue's facts were read on their own). A job with `expect_success_every` still reads its wait on its own |
| `GET /queues` with 100,000 queued runs in one queue | mean 80 ms, p95 83–101 ms, 8 statements (release build, 2026-12-01). It counts every queued run, rather than stopping at 500, in the same statement as the 500 that have waited longest, so the count and their reasons agree; a separate count statement took 56 ms but could disagree with the reasons |
| One pruning pass over 60,000 chains past their retention | 2.4 s, in debug and release builds alike, measured 2026-11-23 over TCP; every chain removed except the one holding the job's latest success, while pruning still added the removed runs to day totals (dropped by decision 83). The code before decision 71 took 8.4 s in a debug build but 2.3–2.6 s in a release build, so the rewrite made no difference to an optimized build |

## What the numbers say

- **The claim does not slow down with a long queue.** It walks the partial index on queued runs in
  priority order and stops at the first it can take.
- **A heartbeat is cheap**, because it changes no indexed column and Postgres rewrites the row in
  place. An hour-long run's 240 heartbeats cost about 30 ms of database time.
- **A single run's latency is the poll interval.** Workers look for work every `poll` (200 ms in
  the test product, 1 s by default). Throughput, not latency, is what the slots give.
- **A child per run costs a single run nothing**, because each slot starts its next child when a
  run ends, before it claims again. Starting the child at the run instead added about 10 ms and
  missed a poll at the 95th percentile.
- **Short runs back to back are bound by child start-up**: each slot waits about 14 ms for its
  next child in a debug build with 8 slots busy, so 2,000 no-op runs take four times as long as on
  reused children. A product with a heavy start-up (large dependencies, connections made eagerly)
  pays it on every run; measure its own binary for frequent short jobs
  ([decision 91](decisions.md#91-one-child-per-run)).
- **Pruning keeps up.** The first measurement found that one hourly pass removed only 500 chains,
  about 12,000 runs a day, below the volume the engine is sized for. Pruning now deletes batch
  after batch, for up to five minutes a pass, at about 25,000 chains a second here (60,000 in 2.4 s).
- **An index on chains by first job and start time did not help pruning** (12.7 s with it against
  9 s without), so it was not added.


## At scale

How the engine behaves with many workers, slots, queued runs and schedules is in
[Scale](scale.md).
