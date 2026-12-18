# Contributing to downbeat

Read [docs/architecture.md](docs/architecture.md) first if you are changing the engine.

## Setup

Requires **Linux** (workers use process groups, parent-death signals, and `/proc`),
[mise](https://mise.jdx.dev) (pins `shellcheck`, `actionlint` and `cargo-audit` in [`mise.toml`](mise.toml)),
Rust from [`rust-toolchain.toml`](rust-toolchain.toml), `python3`, and [Podman](https://podman.io)
(runs a throwaway Postgres for tests — no running database or credentials needed).

```sh
mise install
mise run check
```

## Commands

Run `mise tasks` for the full list. Longer tasks live in [`mise-tasks/`](mise-tasks) as plain bash
so CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) can run `mise-tasks/check` without
mise.

| Command | Purpose |
| --- | --- |
| `mise run check` | Full check suite: `rustfmt`, `clippy` (`-D warnings`), `shellcheck`, `check-links`, `check-vocabulary`, `cargo doc -D warnings`, market example `check`, `cargo package`, and `test-rust`; also `actionlint` and `cargo audit` when installed. Run before opening a PR. |
| `mise run fmt` | Format Rust code. |
| `mise run test-rust [args]` | Run Rust tests against a throwaway podman Postgres (`args` pass to `cargo test`). |
| `mise run audit` | Check the dependencies for known vulnerabilities. |
| `mise run demo` | Run the market example locally with a throwaway Postgres and console (no sign-in). |
| `mise run measure` / `measure-scale` | Opt-in release benchmarks (`tests/e2e/tests/measure*.rs`). |

## Tests

[`mise-tasks/test-rust`](mise-tasks/test-rust) starts an ephemeral Postgres container, exports
`TESTS_DATABASE_URL`, and runs `cargo test --workspace` (or the `-p` package you pass):

```sh
mise run test-rust -p downbeat-e2e --test e2e rpc::   # one e2e module
mise run test-rust -p downbeat schedule              # matching unit tests
```

Test each behaviour in the cheapest layer that shows it, through the public API where that layer
has one:

- **End-to-end tests** in [`tests/e2e/tests/`](tests/e2e/tests) cover what only the real stack
  shows: SQL, locks and races, processes, the RPC wire, `InAppClient`, and the console's HTML
  (`scraper` + `data-test` attributes). Each test gets its own database (`Database::fresh()`). Use
  the helpers in [`tests/e2e/tests/support`](tests/e2e/tests/support), and wait for a state, not a
  fixed sleep.
- **Simulator and crate tests** in [`crates/downbeat/tests/`](crates/downbeat/tests) cover rules
  decided in plain code (schedules, dates, conditions, hand-overs, `check`), without Postgres or a
  wall clock. Compile-fail cases use `trybuild`.
- **Unit tests** beside the code (`#[cfg(test)]`) cover pure calculations and parsing with many
  edge cases.
- [`tests/guide`](tests/guide) compiles every `rust` block in the READMEs and `docs/`.
- `DEV_PG_IMAGE=docker.io/library/postgres:17.12` runs the tests on the oldest supported Postgres, as
  CI also does. `E2E_CHAOS_SEED` replays a failed chaos test.
- Worktrees share one Cargo build directory, so run e2e suites one worktree at a time.

## Code style

- **Plain, self-describing names** using the domain terms (`run`, `chain`, `turn`, `fence`,
  `occurrence`, `task`).
- **Docs and comments**: every module has a `//!` doc; public items require `///` docs
  (`missing_docs` is enforced). Comments explain *why*, not *what*. Keep `README.md` and `docs/`
  short and limited to the basics.
- **Formatting and lints**: `rustfmt` ([`rustfmt.toml`](rustfmt.toml), 120 cols) and Clippy
  pedantic with `-D warnings`. `unsafe` is denied except process spawning (`process.rs`,
  `child_process/mod.rs`), with a `SAFETY` comment.
- **Errors**: preserve error sources; library crates use `thiserror` enums, never `anyhow`.
- **Single source for rules**: keep shared rules in one module (`reasons.rs`, `store::ending`,
  `store::cancel`, `starting.rs`).

## Adding a migration

1. Add `crates/downbeat/migrations/000N_<what>.sql` with every object qualified by `downbeat.`
   and every constraint named (`<table>_pk`, `<table>_<other table>_fk`, or what it ensures), on its
   own line after the table's columns.
2. Register it in `MIGRATIONS` in [`crates/downbeat/src/store/migrate.rs`](crates/downbeat/src/store/migrate.rs).
3. Keep migrations additive for rolling deploys (set `breaking: true` only when older builds must
   refuse to start). Never edit a released migration. Cover it with an e2e test.

## Releasing

1. Bump `version` in [`Cargo.toml`](Cargo.toml) and its three path dependencies in
   `[workspace.dependencies]`.
2. Run `mise run check` and merge to `main`.
3. Push tag `v<version>`. [`.github/workflows/release.yml`](.github/workflows/release.yml) verifies
   the tag matches `Cargo.toml`, runs `mise-tasks/check`, publishes `downbeat-macros`,
   `downbeat-client`, and `downbeat` to crates.io via Trusted Publishing, and creates the GitHub
   Release. A run that failed half way can be run again: it passes over the crates already
   published.

## Pull requests

Keep PRs focused on one change, run `mise run check`, and attach light/dark/mobile screenshots for
console UI changes. Contributions are licensed under the [MIT license](README.md#license).
