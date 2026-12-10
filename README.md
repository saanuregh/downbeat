# downbeat

downbeat schedules, chains, retries and observes tasks that you write as typed async Rust functions.
You embed it as a library in your own binary, and it needs only your existing Postgres.

- **Postgres is the only dependency.** No broker, no leader election, no extra service. Runs,
  schedules, leases and history live in a `downbeat` schema in your database.
- **Tasks are typed.** A task is an `async fn` with `#[task]`. Its input and output are Rust types, and
  a link between tasks whose types do not fit fails to compile.
- **Every outcome has a reason.** Every queued, skipped, failed or expired run, and every occurrence
  that did not run, carries a sentence such as "Skipped: input unchanged since the run at 19:15."
- **Child processes contain failures.** Each run happens in a child process the worker supervises.
  A function that panics, leaks memory or hangs breaks only its own run. Leases and fencing make
  sure a run is recorded as ended exactly once.
- **The console and the API are built in.** The server serves both. The console's pages sign
  people in with OpenID Connect and ask for a confirm, most with a preview, before every action.
  The HTTP API takes a bearer key per caller.

## A taste

From the [market example](crates/downbeat/examples/market/main.rs): every half hour during market
hours the product fetches prices; whenever they changed, it builds candles.

```rust
#[task]
async fn fetch_prices(run: Run, date: ForDate, market: &Market) -> TaskResult<Prices> {
    run.progress("asking the exchange");
    let count = market.exchange.prices_for(*date, run.now());
    if count == 0 {
        return skip("the exchange has published nothing yet");
    }
    Ok(Prices { date: *date, count, digest: format!("{:x}", u64::from(count) * 2_654_435_761), fetched_at: run.now().to_rfc3339() })
}

const HEAVY: Queue = Queue::named("heavy");

#[task]
async fn build_candles(run: Run, prices: Prices) -> TaskResult<Candles> {
    let mut built: u32 = run.last_checkpoint().unwrap_or(0);
    while built < prices.count {
        built = (built + 10).min(prices.count);
        run.progress(format!("{built} of {} candles", prices.count));
        run.checkpoint(&built).await?;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if run.asked_to_stop() {
            return Err(TaskError::msg("stopped on request"));
        }
    }
    Ok(Candles { date: prices.date, rows: built })
}

/// Every half hour of the session, from the open at 09:15 to 15:15, the last before the close.
fn half_hours_of_the_session() -> Vec<downbeat::chrono::NaiveTime> {
    (0..13).map(|step| time!("09:15") + downbeat::chrono::TimeDelta::minutes(30 * step)).collect()
}

fn market_hours(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(fetch_prices)
        .dates(trading_days)
        .retries(2)
        .retry_after(10.seconds()..=2.minutes())
        .keep_chains_at_most(50)
        .schedule(daily_at(half_hours_of_the_session()));
    pipeline.task(build_candles).queue(HEAVY).timeout(30.minutes()).after(fetch_prices.when_changed());
    pipeline.task(export_csv).after(build_candles);
}
```

A task's pipeline entry says which dates it has (`dates`), how it runs (`retries`, `timeout`,
`queue`), what starts it and what it follows; a link's `.when_changed()` skips a run when the
parent handed over the same as last time. `Market` is the product's state, which a task takes by
reference; a task that takes another state does not compile in this pipeline.

## Quick start

You need Linux and the Rust toolchain in [`rust-toolchain.toml`](rust-toolchain.toml).

With [mise](https://mise.jdx.dev), which installs the other pinned tools, and
[podman](https://podman.io), which runs a throwaway Postgres:

```sh
mise install
mise run demo
```

This runs the example product as server and worker, with its console and no sign-in. Open the
address it prints. Ctrl-C stops everything and removes the database.

Without mise, with a running Postgres:

```sh
createdb downbeat_demo
export DOWNBEAT_DATABASE_URL=postgres://localhost/downbeat_demo
export MARKET_ENV=dev
export DOWNBEAT_QUEUES=default=4,heavy=1
export DOWNBEAT_LOCAL=true
cargo run -p downbeat --example market -- server worker
```

`MARKET_ENV=dev` is the example's own variable: it picks the example's dev deployment, which fetches
prices every five minutes all day so there is always something to watch.

Then open <http://127.0.0.1:7400>.

## Pick your path

| You are | Start with |
| --- | --- |
| A product developer writing tasks | [Build](docs/build/quick-start.md): quick start, tasks, pipelines, schedules, testing |
| An operator deploying the product | [Run](docs/run/deploy.md): deploy, console setup, sizing, upgrades, monitoring |
| Someone handling runs day to day | [Operate](docs/operate/runs.md): reading runs, actions, console screens |
| Another service that starts or reads tasks | [Integrate](docs/integrate/api.md): the API and the Rust client |
| Looking up a command, variable or method | [Reference](docs/reference/cli.md): command line, environment, API |
| A contributor changing the engine | [Engine](docs/engine/spec.md): specification, architecture, performance |

The [documentation map](docs/README.md) lists every page.

## Crates

| Crate | What it is |
| --- | --- |
| [`downbeat`](crates/downbeat) | The engine: tasks, pipelines, schedules, the server and worker roles, the console and the API. Your product depends on this one. |
| [`downbeat-client`](crates/downbeat-client) | The API client, for services that only call downbeat. `downbeat` re-exports it as `downbeat::rpc`. |
| [`downbeat-macros`](crates/downbeat-macros) | `#[task]`, `#[program]` and `#[derive(TaskData)]`. Re-exported by `downbeat`. |
| [`crates/downbeat/examples/market`](crates/downbeat/examples/market) | A small, complete example product. |
| [`tests/e2e`](tests/e2e) | End-to-end tests that run a test product as real processes. |
| [`tests/guide`](tests/guide) | Compiles every Rust sample in this README and in `docs/`. |

## Status

downbeat has not been released yet. Its Rust interfaces, its database schema and the API may
change before 1.0. The crates need the Rust version in the workspace's `rust-version` ([`Cargo.toml`](Cargo.toml))
or newer. It runs on Linux only, because the worker relies on process groups, the parent-death
signal and `/proc`.

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md). Report
vulnerabilities as described in [SECURITY.md](SECURITY.md), not in a public issue.

## License

Licensed under the [MIT license](LICENSE).
