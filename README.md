<img src="crates/downbeat/src/console/assets/favicon.svg" alt="" width="72" height="72">

# downbeat

downbeat is a job scheduler for Rust products. You write tasks as typed async Rust functions, embed
downbeat as a library in your binary, and run everything against your existing Postgres.

- **Postgres is the only dependency.** No broker, no leader election, no extra service. State lives
  in a `downbeat` schema.
- **Typed tasks and pipelines.** Tasks are `async fn`s marked `#[task]`. Mismatched inputs, outputs,
  or shared state fail to compile.
- **Child-process isolation.** Workers run each task in a child process with leases and fencing, so
  a panic, leak, or hang affects only that run.
- **Built-in console and JSON-RPC API.** The server serves both, with OIDC sign-in for the console,
  bearer API keys for services, optional email allowlists, environment or Postgres-backed roles
  (with `/access` UI and `Definition::role`), and a custom `Definition::access_for` hook.

## Example

Adapted from [`crates/downbeat/examples/market/main.rs`](crates/downbeat/examples/market/main.rs):

```rust
#[task]
async fn fetch_prices(run: Run, date: ForDate, market: &Market) -> TaskResult<Prices> {
    run.progress("asking the exchange");
    let count = market.exchange.prices_for(*date, run.now());
    if count == 0 {
        return not_ready("the exchange has published nothing yet");
    }
    Ok(Prices { date: *date, count, digest: format!("{:x}", u64::from(count) * 2_654_435_761), fetched_at: run.now().to_string() })
}

const HEAVY: Queue = Queue::named("heavy");

#[task]
async fn build_candles(run: Run, prices: Prices) -> TaskResult<Candles> {
    let mut built: u32 = run.last_checkpoint().unwrap_or(0);
    while built < prices.count {
        built = (built + 10).min(prices.count);
        run.progress(format!("{built} of {} candles", prices.count));
        run.checkpoint(&built).await?;
        if run.asked_to_stop() {
            return fail("stopped on request");
        }
    }
    Ok(Candles { date: prices.date, rows: built })
}

fn market_hours(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(fetch_prices)
        .dates(trading_days)
        .retries(2)
        .schedule(daily_at([time!("09:15"), time!("12:15"), time!("15:15")]));
    pipeline.task(build_candles).queue(HEAVY).timeout(30.minutes()).after(fetch_prices.when_changed());
    pipeline.task(export_csv).after(build_candles);
}
```

## Quick start

Requires Linux, the Rust toolchain in [`rust-toolchain.toml`](rust-toolchain.toml), and
[podman](https://podman.io) (or a running Postgres 16+).

With [mise](https://mise.jdx.dev) and podman (starts a throwaway Postgres and opens the console
with no sign-in; run `DOWNBEAT_LOCAL_ROLE=viewer mise run demo` to preview read-only mode):

```sh
mise install
mise run demo
```

Without mise, against an existing Postgres:

```sh
createdb downbeat_demo
export DOWNBEAT_DATABASE_URL=postgres://localhost/downbeat_demo  # a password can go in DOWNBEAT_DATABASE_PASSWORD
export MARKET_ENV=dev
export DOWNBEAT_QUEUES=default=4,heavy=1
export DOWNBEAT_LOCAL=true
cargo run -p downbeat --example market -- server worker
```

Then open <http://127.0.0.1:7400>.

## Docs

- [Getting started](docs/getting-started.md) — writing tasks, pipelines, schedules, and tests
- [Running and deploying](docs/running.md) — roles, environment variables, console/OIDC, migrations
- [Access control](docs/access-control.md) — email allowlists, environment or database-backed roles, custom access areas and queue pauses, and local role previews
- [API and clients](docs/api.md) — JSON-RPC over HTTP, `downbeat-client`, and `InAppClient`
- [Architecture](docs/architecture.md) — process model, workspace layout, and where to read the code

For deeper details, run `cargo doc --open`, `<binary> --help`, or read the source directly.

## Crates

| Crate | Role |
| --- | --- |
| [`downbeat`](crates/downbeat) | Engine, CLI, server, worker, console, and testing kit. |
| [`downbeat-client`](crates/downbeat-client) | HTTP JSON-RPC client and types (re-exported as `downbeat::rpc`). |
| [`downbeat-macros`](crates/downbeat-macros) | `#[task]` and `#[derive(TaskData)]` (re-exported by `downbeat`). |

## Status

Pre-1.0: Rust APIs, schema, and RPC may change. Linux only (workers rely on process groups,
parent-death signals, and `/proc`).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md), [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md), and
[SECURITY.md](SECURITY.md).

## License

Licensed under the [MIT license](LICENSE).
