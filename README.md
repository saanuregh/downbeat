# downbeat

downbeat schedules, chains, retries and observes jobs that you write as typed async Rust
functions. You embed it as a library in your own binary, and it needs only your existing
Postgres. Each run happens in a child process that the worker supervises. Every state comes with
one plain sentence that says why. A web console and a JSON-RPC API, both served by the scheduler,
let people and programs see and act on everything.

## Why downbeat

- **Postgres is the only dependency.** It needs no broker, no leader election and no extra
  service. Runs, schedules, leases and history live in a `downbeat` schema in your database.
- **Jobs are typed.** A job is an `async fn` with `#[job]`. Its input and output are Rust types.
  A link from one job to another fails to compile when the types do not fit.
- **Every outcome has a reason.** Every queued, skipped, failed or expired run, and every
  occurrence that did not run, carries a sentence such as "Skipped: input unchanged since the run
  at 19:15."
- **Child processes keep failures contained.** A function that panics, aborts, leaks memory or
  hangs breaks only its own run. The worker kills the child, records what happened and goes on.
  Leases and fencing (a counter that locks out a worker that lost its run) make sure a run is
  recorded as ended exactly once.
- **The console is built in.** The scheduler serves it: server-rendered pages, a preview before
  every action, and sign-in with OpenID Connect. It keeps no database of its own.
- **Programs use JSON-RPC.** One method for every operation the console offers, on `POST /rpc`,
  with a bearer key per caller. The scheduler holds only the keys' hashes.

## A taste

This code is taken from [`examples/market`](crates/downbeat/examples/market/main.rs). Every half hour during
market hours the product fetches prices. Whenever they changed, it builds candles.

```rust
#[job(attempts = 3, backoff = 10.seconds()..=2.minutes(), keep_runs_at_most = 50)]
async fn fetch_prices(run: Run, date: ForDate, exchange: &Exchange) -> JobResult<Prices> {
    run.progress("asking the exchange");
    let count = exchange.prices_for(*date, run.now());
    if count == 0 {
        return skip("the exchange has published nothing yet");
    }
    Ok(Prices { date: *date, count, digest: format!("{:x}", u64::from(count) * 2_654_435_761), fetched_at: run.now().to_rfc3339() })
}

#[job(queue = "heavy", timeout = 30.minutes(), max_memory = 512.mib())]
async fn build_candles(run: Run, prices: Prices) -> JobResult<Candles> {
    let mut built: u32 = run.last_checkpoint().unwrap_or(0);
    while built < prices.count {
        built = (built + 10).min(prices.count);
        run.progress(format!("{built} of {} candles", prices.count));
        run.checkpoint(&built)?;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if run.is_cancelled() {
            return Err(JobError::msg("stopped on request"));
        }
    }
    Ok(Candles { date: prices.date, rows: built })
}

fn market_hours(pipeline: &mut Pipeline) {
    // In the demo's `dev` environment it fetches every five minutes, all day.
    pipeline
        .job(fetch_prices)
        .dates(trading_days)
        .schedule(every(30.minutes()).between("09:15", "15:30").varies_in(["dev"], |_| every(5.minutes())));
    pipeline.job(build_candles).after(fetch_prices).if_changed();
    pipeline.job(export_csv).after(build_candles);
}
```

Each job's policies (`attempts`, `timeout`, `max_memory`) are written on the job itself. When it
runs and what it follows are written in the pipeline function.

## Quick start

You need Linux and the Rust toolchain named in [`rust-toolchain.toml`](rust-toolchain.toml).

With [mise](https://mise.jdx.dev), which installs the other pinned tools, and
[podman](https://podman.io), which runs the throwaway Postgres:

```sh
mise install
mise run demo
```

This starts a throwaway Postgres and runs the example product as scheduler and worker, with its
console and no sign-in. Open the address it prints. Ctrl-C stops everything and removes the
database.

Without mise, with a running Postgres:

```sh
createdb downbeat_demo
export DOWNBEAT_DATABASE_URL=postgres://localhost/downbeat_demo
export DOWNBEAT_ENVIRONMENT=dev
cargo run -p downbeat --example market -- scheduler worker --queues default=4,heavy=1 --local
```

Then open <http://127.0.0.1:7400>.

To add downbeat to your own product, read [Getting started](docs/guide/01-getting-started.md).

## Crates

| Crate | What it is |
| --- | --- |
| [`downbeat`](crates/downbeat) | The engine: jobs, pipelines, schedules, the scheduler and worker roles, the console, and the RPC with its Rust client (`downbeat::rpc`). Your product depends on this one. |
| [`downbeat-macros`](crates/downbeat-macros) | `#[job]`, `#[command]` and `#[derive(JobData)]`. Re-exported by `downbeat`. |
| [`crates/downbeat/examples/market`](crates/downbeat/examples/market) | A small, complete example product. |
| [`tests/e2e`](tests/e2e) | End-to-end tests that run a test product as real processes. |
| [`tests/guide`](tests/guide) | Compiles every Rust sample in this README and the user guide. |

## Documentation

- [Documentation index](docs/README.md)
- [User guide](docs/guide/01-getting-started.md): how to write jobs, pipelines and schedules, and
  how to run them
- [Behavioural specification](docs/spec.md): the exact rules
- [Architecture](docs/architecture.md): for contributors
- [Reference](docs/reference/cli.md): command line, configuration, [RPC](docs/reference/rpc.md)

## Status

downbeat is at version 0.1 and has not been released yet. Its APIs, its database schema and its
RPC may change before 1.0. The crates need the Rust version in the workspace's `rust-version`
([`Cargo.toml`](Cargo.toml)) or newer. It runs on Linux only, because it relies on process groups,
the parent-death signal and `/proc`. See [CHANGELOG.md](CHANGELOG.md) for what 0.1 contains, and
the guide for [known limits](docs/guide/05-running.md#known-limits).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md). Please
report vulnerabilities as described in [SECURITY.md](SECURITY.md), not in a public issue.

## License

Licensed under the [MIT license](LICENSE).
