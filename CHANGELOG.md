# Changelog

All notable changes to downbeat are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Until 1.0, a minor version may break APIs, the
database schema or the RPC.

## [0.1.0] - Unreleased

The first version. The [guide](docs/guide/01-getting-started.md) describes everything in it.

### Added

- **Jobs:** typed async functions with `#[job(…)]`, programs with `#[command(…)]`, `JobData`
  inputs and outputs, policies, dated jobs (`date: ForDate`) and dependencies, and runs that
  succeed with warnings (`run.warn`). A job's `.dates` rule, which may read its input and applies
  to undated jobs too, skips a run for a date the job does not have (`date_off`) whatever started
  it, and `.not_before` holds a date's run until the date is ready ([jobs](docs/guide/02-jobs.md)).
- **Pipelines:** links between jobs, joins, conditions, needs, and the same-work rule
  ([pipelines](docs/guide/03-pipelines.md)).
- **Schedules:** daily times and intervals in a time zone, day rules, calendars, overrides,
  environments with per-environment variants, and one schedule per input
  ([schedules](docs/guide/04-schedules.md)).
- **Runtime:** scheduler and worker roles in the product's binary, with no leader; a child
  process per function run, leases, heartbeats and a reaper; migrations on start or as a step
  ([running](docs/guide/05-running.md)).
- **RPC and clients:** JSON-RPC 2.0 on the scheduler's `POST /rpc`, with a method for every
  operation and bearer keys from a callers file, the Rust client `downbeat::rpc::Client` (with a typed
  `start` for jobs declared with `job_name!`), and
  `InAppClient` ([RPC and client](docs/guide/07-api-and-client.md),
  [reference](docs/reference/rpc.md)).
- **Console:** served by the scheduler, rendered on the server, with a preview before every
  action, times in the definition's zone, sign-in through OpenID Connect and no database of its
  own ([console](docs/guide/06-console.md)).
- **Operations:** pauses, cancels, retries, backfills, events, `check` with a committed snapshot,
  and pruning ([operations](docs/guide/08-operations.md), [running](docs/guide/05-running.md)).
- **Project:** the example product (`crates/downbeat/examples/market`), `mise run demo`, end-to-end tests against a
  throwaway Postgres, compiled documentation samples, and measurements
  ([performance](docs/performance.md), [scale](docs/scale.md)).

### Changed

- **The console is part of the scheduler.** The separate `downbeat-console` program and its
  React screens are gone; the scheduler serves a server-rendered console, built on Topcoat, on
  its `--listen` address when given `--console <file>` or `--local`. Whoever the sign-in admits
  may do everything; grants and `first_administrators` are removed.
- **The REST control API became JSON-RPC.** `/v1/…` is replaced by `POST /rpc`, with one method
  per operation and `preview: true` on every changing method. Callers authenticate with a bearer
  key whose SHA-256 is in the callers file (`keygen --name` prints both); a callers file in the
  old format is refused.
- **Removed:** signed Ed25519 request tokens, scopes and `max_scope`, `acts_for_people`,
  per-caller rate limits and refusal reports, `/version`, `downbeat call` and `downbeat start`,
  and the crates `downbeat-api`, `downbeat-client` and `downbeat-console`. The RPC's types and
  client are in `downbeat::rpc`, and `job_name!` is `downbeat::job_name!`.
- The market example moved to `crates/downbeat/examples/market`, a Cargo example of `downbeat`.
- `downbeat::prelude` re-exports `Serialize` and `Deserialize`, which every `JobData` type
  derives ([decision 158](docs/decisions.md#158-the-prelude-brings-serialize-and-deserialize)).
- The market example shows every feature in the guide, in three more pipelines (`accounts`,
  `reports`, `batch`), so `mise run demo` has each one to look at; its stand-in exchange now
  publishes by the clock, so `fetch_prices` succeeds after the open.
- Rust upgraded to the version in `rust-toolchain.toml`, and dependencies updated.

[0.1.0]: https://github.com/downbeat-rs/downbeat
