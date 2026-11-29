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
| 2,000 queued runs on one worker with 8 slots | 0.81 s, about 2,500 runs a second |
| One run alone, from the request to its end, on a reused child | mean 203 ms |
| The same on a fresh child (`fresh_process`) | mean 213 ms; 95th percentile 404 ms |
| A `/runs` page of 100 queued runs | mean 3.4 ms, 95th percentile 10.2 ms, 5 statements (release build, 2026-11-23; 31.5 ms and 601 statements before reasons were worked out for the whole page at once) |
| One pruning pass over 60,000 chains past their retention | 2.4 s, in debug and release builds alike, measured 2026-11-23 over TCP; every chain removed except the one holding the job's latest success, while pruning still added the removed runs to day totals (dropped by decision 83). The code before decision 71 took 8.4 s in a debug build but 2.3–2.6 s in a release build, so the rewrite made no difference to an optimized build |

## What the numbers say

- **The claim does not slow down with a long queue.** It walks the partial index on queued runs in
  priority order and stops at the first it can take.
- **A heartbeat is cheap**, because it changes no indexed column and Postgres rewrites the row in
  place. An hour-long run's 240 heartbeats cost about 30 ms of database time.
- **A single run's latency is the poll interval.** Workers look for work every `poll` (200 ms in
  the test product, 1 s by default). Throughput, not latency, is what the slots give.
- **A fresh child adds about 10 ms** to a run on this machine. Its 95th percentile includes one
  missed poll. A product with a heavy start-up (large dependencies, connections made eagerly) should
  measure its own binary before using `fresh_process` for frequent jobs.
- **Pruning keeps up.** The first measurement found that one hourly pass removed only 500 chains,
  about 12,000 runs a day, below the volume the engine is sized for. Pruning now deletes batch
  after batch, for up to five minutes a pass, at about 25,000 chains a second here (60,000 in 2.4 s).
- **An index on chains by first job and start time did not help pruning** (12.7 s with it against
  9 s without), so it was not added.
