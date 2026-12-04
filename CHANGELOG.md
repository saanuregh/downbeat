# Changelog

All notable changes to downbeat are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Until 1.0, a minor version may break APIs, the
database schema or the control API.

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
- **Control API and clients:** a signed HTTP API, the Rust client, `downbeat call`, and
  `InAppClient` ([API and client](docs/guide/07-api-and-client.md),
  [reference](docs/reference/http-api.md)).
- **Console:** sign-in through OpenID Connect, grants in its configuration file, no database of
  its own, and screens embedded in a release binary for Linux
  ([console](docs/guide/06-console.md)).
- **Operations:** pauses, cancels, retries, backfills, events, `check` with a committed snapshot,
  and pruning ([operations](docs/guide/08-operations.md), [running](docs/guide/05-running.md)).
- **Project:** the example product `examples/market`, `mise run demo`, end-to-end tests against a
  throwaway Postgres, compiled documentation samples, and measurements
  ([performance](docs/performance.md), [scale](docs/scale.md)).

[0.1.0]: https://github.com/downbeat-rs/downbeat
