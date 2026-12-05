# Contributing to downbeat

Thank you for helping. This page says how to set up, how to check your change, and the rules the
code follows. Read [docs/engine/architecture.md](docs/engine/architecture.md) first if you are
changing the engine, and [docs/engine/spec.md](docs/engine/spec.md) for the rules it must keep. The
[docs map](docs/README.md) lists every page by reader.

## Setup

You need:

- Linux. The worker uses process groups, the parent-death signal and `/proc`, and the tests run
  real worker processes.
- [mise](https://mise.jdx.dev), which installs the tools pinned in [`mise.toml`](mise.toml) and
  locked in [`mise.lock`](mise.lock): actionlint and shellcheck. The Rust toolchain is pinned in
  [`rust-toolchain.toml`](rust-toolchain.toml) and installed by rustup.
- python3, which `mise run check-links` uses (CI's runner has it).
- [Podman](https://podman.io), which runs the tests' throwaway Postgres in a container. The tests
  need no running database and no credentials.

Then:

```sh
mise install
mise run check
```

## Tasks

`mise tasks` lists them all. The longer ones are plain bash files in
[`mise-tasks/`](mise-tasks), which run without mise too.

| Command | What it does |
| --- | --- |
| `mise run check` | Every check, in [`mise-tasks/check`](mise-tasks/check): `cargo fmt --check`; Clippy with warnings as errors; shellcheck and actionlint; the API docs with warnings as errors; the example's schedule snapshot; `check-links`; and `test-rust`. Run it before you open a pull request. |
| `mise run fmt` | Format the Rust code. |
| `mise run check-links` | Check the relative links and their anchors in the READMEs, `AGENTS.md`, `CONTRIBUTING.md`, `SECURITY.md`, `docs/` and `.github/`, with python3. |
| `mise run test-rust [args]` | Every Rust test against a throwaway Postgres; arguments go to `cargo test`. |
| `mise run demo` | Run the example product, with its console, locally, with a throwaway database and no sign-in. |
| `mise run measure` | Measure the engine's hot paths in a release build, against Postgres with its data on disk and `fsync=on` ([hot paths](docs/engine/performance.md#hot-paths)). |
| `mise run measure-scale` | Measure the engine at increasing scale, in a release build ([at scale](docs/engine/performance.md#at-scale)). |
| `mise run vendor-htmx <version> <sha256>` | Replace the console's copy of htmx with a release, refusing a download whose SHA-256 differs; a test then checks the file against the recorded hash. |

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) does not use mise. It installs its own
tools and runs `mise-tasks/check` directly, with the Dex sign-in test always on; its
runners have no actionlint, so that one step is skipped there.

## How the tests run

[`mise-tasks/test-rust`](mise-tasks/test-rust) starts Postgres in a podman container (the image is
named in [`mise-tasks/postgres.sh`](mise-tasks/postgres.sh)), with its data in memory, trust
authentication and its port on 127.0.0.1 only, and removes it on exit; `DEV_PG_ON_DISK=1` puts
the data in a volume on disk instead, as `mise run measure` does. It exports
`TESTS_DATABASE_URL`, and runs `cargo test --workspace`. Arguments are passed to `cargo test`:

```sh
mise run test-rust -p downbeat-e2e --test e2e rpc::   # one subject's end-to-end tests (a folder module)
mise run test-rust -p downbeat schedule            # unit tests whose name matches
```

| Layer | Where | Use it for |
| --- | --- | --- |
| Unit | `#[cfg(test)] mod tests` beside the code | Pure calculation and parsing with many edge cases: schedule times, hashes, the API keys, the console's input forms and times. |
| Authoring | `crates/downbeat/tests/authoring.rs` | The product-facing API compiles and behaves as the docs say. |
| Check | `crates/downbeat/tests/check.rs`, `registry_problems.rs` | `check` names each mistake. |
| Compile errors | `crates/downbeat/tests/macro_signatures.rs` with `compile_fail/` | `trybuild` cases: a wrong `#[job]` or `#[program]` signature does not compile, with a clear message. Keep only cases whose compiler output lists no engine internals. |
| Engine steps | `tests/e2e/tests/pruning/old_chains.rs` and others that use `downbeat::measure` | One engine step against the throwaway cluster, run through `mise run test-rust`. `downbeat::measure` exists only with downbeat's `measure` cargo feature, which `tests/e2e` turns on. |
| End to end | `tests/e2e/tests/` | One test binary, `e2e`: `main.rs` declares one folder module per subject (`chains/`, `lifecycle/`, `rpc/`, …), each test in the file for its subject, with shared helpers in `support/`. Behaviour through real processes: a test product (`tests/e2e/src/lib.rs`) as server and workers, used only as callers and people use it: the RPC through `downbeat::rpc::Client` (`support/rpc.rs`), `InAppClient`, and the console (`support/console.rs`). |
| Console | `tests/e2e/tests/console/` | The console as a person uses it, with no browser: pages fetched over HTTP and read with [`scraper`](https://docs.rs/scraper) through their `data-test` hooks, and actions posted as the real forms, preview then confirm. Give every element a test reads a `data-test` attribute. |
| Real sign-in | `tests/e2e/tests/sign_in/dex.rs` | The console signing a person in through Dex. Needs `TESTS_DEX` naming a `dex` binary; `mise-tasks/test-rust` sets it when `dex` is on `PATH` (for example `nix shell nixpkgs#dex-oidc`). Otherwise it reports itself skipped. CI always runs it. |
| Docs | `tests/guide` | Every `rust` block in the README and in every page under `docs/` compiles, one module per page, so a later sample may use what an earlier one on the same page defined. Blocks written with "…" are syntax templates and are skipped; mark every other block with its language (`sh`, `json`, `toml`, `text`). A sample may use the names in `tests/guide/src/scaffold.rs`, `downbeat` and `downbeat_client`. |
| Example | `crates/downbeat/examples/market/tests.rs` | The test kit (`downbeat::testing`) on a real definition: schedules on any date, and a job run with a `TestRun`, with no database. |
| Measurement | `tests/e2e/tests/measure.rs` | Opt-in (`-- --ignored`): `mise run measure`, the numbers in [hot paths](docs/engine/performance.md#hot-paths). |
| Measurement at scale | `tests/e2e/tests/measure_at_scale.rs` | Opt-in, slow, and needs `pg_stat_statements` and thousands of connections: `mise run measure-scale`, the numbers in [at scale](docs/engine/performance.md#at-scale). |

Prefer an end-to-end test that drives the public API through a realistic scenario. Each test gets
its own database (`Database::fresh()`), so tests run in parallel. Add a job to the test product
when a scenario needs one: general jobs in `tests/e2e/src/lib.rs`, and jobs for one area's rules in
its `tests/e2e/src/*_jobs.rs` module (`misc_jobs.rs` for the rest). A schedule that must not fire
in other tests belongs in the `rules` environment (or one of its own), which only tests that ask
for it start. To see the RPC's raw HTTP answers (status codes, error bodies), post to `/rpc` with
`reqwest` as [`tests/e2e/tests/rpc/calls.rs`](tests/e2e/tests/rpc/calls.rs) does.

Worktrees of this repository share one Cargo build folder, so end-to-end runs in two worktrees at
once can replace each other's test product binary and fail for no reason of their own. Run them one
at a time, or rerun a failure alone before you chase it.

If you change the market example, update its snapshot:

```sh
cargo run -q -p downbeat --example market -- check --snapshot crates/downbeat/examples/market/schedules.snapshot
```

## Code style

The code follows these rules; review applies them.

- **Plain, self-describing names.** `queued_because`, `start_next_date`, `take_back_lost`. Use the
  domain's own words (run, chain, turn, fence, occurrence) as the
  [specification's terms](docs/engine/spec.md) define them.
- **Comments say why, not what.** A comment explains a non-obvious reason, an invariant or an
  intent. Do not restate the code.
- **Every module starts with a `//!` doc** saying what it owns. Public items have `///` docs: the
  workspace's `missing_docs` lint fails the check without them. The e2e test product allows it,
  because a doc comment on its data types would change the field descriptions its tests read.
- **Formatting and lints.** `rustfmt` with [`rustfmt.toml`](rustfmt.toml) (120 columns), and
  Clippy's pedantic set with warnings as errors. `unsafe` is denied except where a process is
  spawned (`process.rs`, `child_process/mod.rs`), and each `unsafe` block has a `SAFETY` comment.
- **One place for each rule.** Reason sentences live in `reasons.rs`; every way a run ends goes
  through `store::ending`; every cancel through `store::cancel`; starting through `starting.rs`.
- **Errors keep their source.** Add context; never swallow or replace an error.
- **Typed errors in the libraries.** The library crates use `thiserror` enums and never `anyhow`
  because callers match on their variants.
- **Dependencies.** Justify a new dependency against the standard library and what the workspace
  already uses, in the pull request. Versions are set once in the workspace `Cargo.toml`.
- **Reasons.** When a rule needs its reason, write it as one "because" clause beside the rule in
  the specification or the architecture page.
- **Docs.** A change to behaviour updates, in the same pull request, the page for each reader it
  affects (`docs/build`, `docs/run`, `docs/operate`, `docs/integrate`), the reference and the
  specification. Docs describe the current design only, with no history; git keeps that. A
  remeasured number in `docs/engine/performance.md` replaces the old one, with its date and setup.

## Adding a migration

The engine's schema is versioned in
[`crates/downbeat/src/store/migrate.rs`](crates/downbeat/src/store/migrate.rs).

1. Add `crates/downbeat/migrations/000N_<what>.sql`. Qualify every name with the `downbeat`
   schema.
2. Add an entry to `MIGRATIONS` with the next `version`, a `name`, and `breaking`.
3. Keep it additive (new tables, nullable or defaulted columns, new indexes), so the previous
   engine keeps working during a rolling deploy. Set `breaking: true` only when an older engine
   must not run against the new schema; it then refuses to start.
4. Never edit a migration that has been released.
5. Each migration runs in one transaction under an advisory lock. Cover it with an end-to-end
   test that exercises the new column or table.

## Releasing

1. Set the workspace's `version` in `Cargo.toml`, and the same `version` on the three path
   dependencies in its `[workspace.dependencies]`.
2. Run `mise run check`.
3. Publish the crates to crates.io in dependency order: `downbeat-macros`, `downbeat-client`,
   then `downbeat`. `tests/e2e` and `tests/guide` are not published. The console is part of
   `downbeat`, so there is nothing else to build or attach.
4. Push a tag `v<version>`.

## Pull requests

- Keep a pull request to one change. Describe what changes for users, and what else it could
  affect.
- Run `mise run check` and say so.
- For a change to the console's screens, run `mise run demo`, look at the changed screens in light
  and dark themes and at phone width, and attach screenshots.
- By contributing, you agree that your contribution is licensed under the MIT license, as the
  [README](README.md#license) says.
