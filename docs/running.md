# Running and deploying

Your product binary runs every downbeat role. Run `<binary> --help` (or `<binary> <cmd> --help`)
for all CLI commands and flags. The source of truth for environment variables is
[`crates/downbeat/src/env.rs`](../crates/downbeat/src/env.rs), and for engine timings is
`downbeat::Settings` in [`crates/downbeat/src/definition.rs`](../crates/downbeat/src/definition.rs).

## Roles

| Command | Role |
| --- | --- |
| `<binary> server` | Fires schedules, drives backfills, delivers `on_event` callbacks, watches overdue tasks, and serves the HTTP API, health endpoints, and console when `DOWNBEAT_LISTEN` is set. |
| `<binary> worker` | Claims runs from the queues in `DOWNBEAT_QUEUES` and runs each in a supervised child process. |
| `<binary> server worker` | Runs both roles in one process (useful for development or small deployments). |

- Every role also runs the **reaper** (recovers lost leases, expires stale runs, prunes history).
- You can run multiple servers and workers of one version against one Postgres database with no leader
  election; see "Deploying a new version" below for two versions.
- Every command refuses to start if an unrecognized `DOWNBEAT_*` variable is set, so typos fail
  immediately. Kubernetes service-link variables injected for a Service named `downbeat` or
  `downbeat-*` (`<PREFIX>_SERVICE_HOST`, `<PREFIX>_SERVICE_PORT*`, `<PREFIX>_PORT`, and
  `<PREFIX>_PORT_*` when `<PREFIX>_SERVICE_HOST` is present) are ignored. Do not use the `DOWNBEAT_`
  prefix for your own product variables.
- If `definition()` varies by environment (e.g. `APP_ENV`), pass the same value to every `server`
  and `worker` process because each builds the definition independently.

## Core environment variables

| Variable | Read by | Default | Purpose |
| --- | --- | --- | --- |
| `DOWNBEAT_DATABASE_URL` | `server`, `worker`, `migrate`, `access`, `health` | Required | `postgres://` or `postgresql://` URL of a Postgres 16+ database (`downbeat` schema): host, port, user, database, and options such as `?sslmode=verify-full&sslrootcert=/certs/ca.pem`. |
| `DOWNBEAT_DATABASE_PASSWORD` | `server`, `worker`, `migrate`, `access`, `health` | None | The database password, taken exactly as written (no URL-encoding), so it can come from an existing secret; a trailing newline counts as part of it. Read only from the environment. |
| `DOWNBEAT_QUEUES` | `worker`, `server worker` | `default=4` | Comma-separated `queue=slots` list (e.g. `default=8,heavy=1`). |
| `DOWNBEAT_LISTEN` | `server` | Off | Bind address for `POST /rpc`, `/healthz`, `/readyz`, and the console (e.g. `0.0.0.0:7400`). Needs `DOWNBEAT_API_KEYS` or the console. |
| `DOWNBEAT_API_KEYS` | `server` | None | Comma-separated `name=<sha256>` entries from `<binary> keygen --name <name>`. |
| `DOWNBEAT_DATABASE_ROLES` | `server` | `false` | `true` to read `viewer`, `operator`, hybrid `admin`, and custom `Definition::role` multi-role grants from `downbeat.access_grant` in Postgres, managed via `<binary> access grant \| revoke \| list` and the console `/access` page. Mutually exclusive with `DOWNBEAT_ROLE_*`, `Definition::access_for`, and `DOWNBEAT_LOCAL=true`; requires `DOWNBEAT_LISTEN`. |
| `DOWNBEAT_LOCAL` | `server`, `start`, `backfill` | `false` | Local development only: binds loopback, skips console sign-in, trusts `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`. Refused with `DOWNBEAT_CONSOLE_URL` on `server`, and with `DOWNBEAT_API_KEY` or a non-loopback `DOWNBEAT_SERVER_URL` on `start` and `backfill`. |
| `DOWNBEAT_LOCAL_ROLE` | `server` | None | Local development only: `viewer`, `operator`, or a `Definition::role` name to preview restricted console and local RPC access when `DOWNBEAT_LOCAL=true` (`admin` is refused). Refused without `DOWNBEAT_LOCAL=true`. |
| `DOWNBEAT_CONNECTIONS` | `server`, `worker` | `8 + slots/2` (max 40) | Max engine Postgres pool connections. A worker opens 2 more for heartbeats, a server with `DOWNBEAT_LISTEN` opens 8 more for its RPC and console, and an `InAppClient` opens up to 4 of its own. |
| `DOWNBEAT_LOG_FORMAT` | all | `text` | `text` or `json` for logs on stderr (filter with `RUST_LOG`, by default `info,sqlx=warn`). |
| `DOWNBEAT_BUILD` | `server`, `worker` | Binary name and content digest | Names the build in the call log and tells servers when a new build takes over. Set it to your release's version or commit for a readable label. |
| `DOWNBEAT_SERVER_URL`, `DOWNBEAT_API_KEY` | `start`, `backfill` | None | The server to call and the key to call it with. |

downbeat takes its Postgres settings only from these two variables:

- Give the password in one place: in the URL (`postgres://engine:secret@db/product`) or in
  `DOWNBEAT_DATABASE_PASSWORD`. Both at once is refused.
- Every command that connects refuses to start while a libpq variable the database library would
  read is set: `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`, `PGHOSTADDR`, `PGPASSWORD`, `PGSSLMODE`,
  `PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY`, `PGAPPNAME`, `PGOPTIONS`, `PGPASSFILE`. `~/.pgpass` is
  never read.
- A server older than Postgres 16 is refused when downbeat connects. On Postgres 16 a claim reads
  each queued run of a paused task, or of a task the claiming worker does not have, that is ahead
  of the first run it can take; 17 and newer skip them inside the index. In measurements, 200,000
  such runs made a claim take from 50 ms to 1 s on 16, the more scattered on disk the slower, instead
  of under 2 ms on 17. Use 17+ where such backlogs grow large.
- Over TLS, downbeat offers the post-quantum `X25519MLKEM768` key exchange first and falls back to a
  classical one. Postgres accepts it only from 18 on, built with OpenSSL 3.5 or newer, once
  `ssl_groups` lists it, such as `ssl_groups = 'X25519MLKEM768:X25519:prime256v1'`; with an older
  OpenSSL that setting stops the server from starting, and Postgres 16 and 17 cannot use it at all.
  A product that turns on sqlx's `tls-rustls` feature or a `tls-rustls-ring*` one makes every
  connection, downbeat's included, classical only.

## Console and TLS

The server listener speaks **plain HTTP**. Terminate TLS at a reverse proxy or load balancer in
front of `DOWNBEAT_LISTEN` and keep the server port on a private network.

Setting `DOWNBEAT_CONSOLE_URL` enables the web console with OpenID Connect sign-in:

- `DOWNBEAT_CONSOLE_URL` — public HTTPS URL (redirect URI is `<url>/auth/callback`).
- `DOWNBEAT_OIDC_ISSUER`, `DOWNBEAT_OIDC_CLIENT_ID`, `DOWNBEAT_OIDC_CLIENT_SECRET` — OIDC provider
  configuration (`RS256`, `ES256`, or `EdDSA` ID tokens required).
- `DOWNBEAT_COOKIE_KEY` — 64 random bytes in base64 (`openssl rand -base64 64`), shared across all
  servers behind the same console URL.
- `DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`, and/or `DOWNBEAT_ALLOWED_GROUPS` — who may
  sign in. `DOWNBEAT_ALLOWED_EMAILS` takes comma- or newline-separated verified email addresses (it
  can be used standalone for `@gmail.com` accounts, or paired with `DOWNBEAT_GROUPS_CLAIM=hd` and
  `DOWNBEAT_ALLOWED_GROUPS=<workspace-domain>` for Google Workspace). `DOWNBEAT_ALLOWED_DOMAINS` and
  `DOWNBEAT_ALLOWED_EMAILS` are ORed together, and intersected (ANDed) with `DOWNBEAT_ALLOWED_GROUPS`
  when groups are set. Open sessions are re-checked against `DOWNBEAT_ALLOWED_DOMAINS` and
  `DOWNBEAT_ALLOWED_EMAILS` on every request, so removing someone and restarting revokes their
  session immediately. For Google Workspace, set `DOWNBEAT_GROUPS_CLAIM=hd` and
  `DOWNBEAT_ALLOWED_GROUPS=<workspace-domain>` instead of relying on `DOWNBEAT_ALLOWED_DOMAINS`
  alone, because unmanaged personal Google accounts can verify a corporate email without carrying an
  `hd` claim. Optional `DOWNBEAT_GROUPS_CLAIM` (default `groups`; accepts a top-level claim name or
  a leading-`/` RFC 6901 JSON Pointer such as `/realm_access/roles` or `/resource_access/my.app/roles`),
  `DOWNBEAT_OIDC_SCOPES` (comma- or space-separated extra OIDC scopes added to `email profile`),
  `DOWNBEAT_SESSION_IDLE_HOURS` (default `1`, max `72`), and `DOWNBEAT_SESSION_ABSOLUTE_HOURS`
  (default `3` or the idle hours when more, max `72`, which is also how long someone removed at the
  provider may keep access).

A browser without a session gets a sign-in page, and goes to the provider when the person clicks
**Sign in**. Every sign-in asks the provider to show its account chooser (`prompt=select_account`), so
a browser already signed in to the provider is not signed in to the console without asking.

To keep console secrets out of task code, run `server` and `worker` as separate processes and pass
console variables only to `server`.

## Access control

By default, every authenticated API key and every admitted console person has full operator access.
downbeat supports three progressive layers:

- **Console email allowlists** (`DOWNBEAT_ALLOWED_EMAILS`, standalone for `@gmail.com` or paired
  with `DOWNBEAT_GROUPS_CLAIM=hd` and `DOWNBEAT_ALLOWED_GROUPS` for Google Workspace), without
  affecting `DOWNBEAT_API_KEYS`.
- **Role-based access** via environment variables (`DOWNBEAT_ROLE_VIEWER`, `DOWNBEAT_ROLE_OPERATOR`)
  or live Postgres multi-role grants (`DOWNBEAT_DATABASE_ROLES=true` supporting `viewer`,
  `operator`, hybrid `admin`, and custom `Definition::role` roles, managed with
  `<binary> access grant | revoke | list` and the console `/access` page) across both the console
  and `DOWNBEAT_API_KEYS`, with RFC 6901 JSON Pointer group claims (`DOWNBEAT_GROUPS_CLAIM`) and
  extra OIDC scopes (`DOWNBEAT_OIDC_SCOPES`).
- **Custom access control** (`AccessArea`, `Access::allow_pause_queue`, and
  `Definition::access_for`) for per-area or per-queue permissions, write-only API keys, or external
  role stores (Postgres, Casbin, OpenID AuthZEN), plus `DOWNBEAT_LOCAL_ROLE` (`viewer`, `operator`,
  or a `Definition::role` name) for local previews.

See [Access control](access-control.md) for complete setup guides, OIDC provider recipes (Google
Workspace, Keycloak, Okta/Authentik, Auth0), Rust examples, testing, and upgrade notes.

## Starting a task by hand

Start a task from its page in the console, with `tasks.start`, or with `<binary> start <task>`; `--help`
lists its options.

- **Preview it first.** The preview says what would become of the task and of every task that follows
  it: run, be held by a pause, wait for a task that has not succeeded and until when, be skipped, or
  expire.
- **A follower that waits goes on by itself** once what it waits for succeeds for the date, whoever
  started that. The run's page shows what follows it, and leads to starting what is missing.
- **`ignore_conditions`** lifts every condition of the task itself. Of the tasks that follow it lifts
  only the rules about dates and times (`dates`, `not_before`, `start_by`, `finish_by`, `ready_by`):
  what they need or wait for still counts.
- To run what a follower lacks first, or to leave a follower out, backfill the one date instead.

## Backfills

A backfill runs a task, and what follows it, for each of the task's dates in a range: one date at a
time, oldest first. Start one from the task's page in the console, with `backfills.start`, or with
`<binary> backfill <task> --from <date> --to <date>`; `--help` lists its options. To fill in what a
task that follows others is missing, start with the first task of its chain: the console offers it.

- **Preview it first.** The preview says what every task of the chain would do on each date, by the
  rules its runs go by: run, be held by a pause, be skipped, or be blocked by a task that has no
  success on record and that the backfill would not run. What only a run's output can settle, it says
  "may". It looks at the first 366 dates.
- **Choose what a blocked task does**, for each task: run what it lacks first on each date it is
  missing (`run_first`), run it without its conditions (`ignore_conditions_of`), or leave it out with
  what follows it (`leave_out`). The console asks before it offers to start.
- A date is **done** unless one of its runs failed, expired, was cancelled, or was skipped because
  something it needs or waits for is missing (`need_not_met`). Any other skip means there was nothing
  to do.
- **Run what is missing.** With `only_missing`, which the console chooses, a backfill passes over each
  date on which the latest run of every task it would run succeeded or had nothing to do. "Run the
  rest…" on an ended backfill's page starts a new one that way.
- Its page in the console, `backfills.get` and `backfills.dates` say what happened on each date and how
  each task fared, a run retried since included. They read the runs, so they show what has not been
  deleted yet.
- A date that is not done stops the backfill, unless it continues on failure. The backfill ends `done`
  only when every date is done; otherwise it ends `failed`, and its reason says why. A run of an earlier
  date that someone retries meanwhile is waited for before the next date starts.
- A follower whose `start_by` or `finish_by` had passed for an old date is skipped (`too_late`).
- **After an upgrade from 0.8 or older**, start a backfill once every server and worker runs the new
  version. An older one ignores `only_missing`, which the console chooses, and what was chosen for a
  task, so it would run every date and every task.
- `on_event` gets one `Event::BackfillEnded`, which needs attention when the backfill `failed`.

## Health, shutdown, and migrations

- **Health checks**: `server` exposes `GET /healthz` and `GET /readyz` on `DOWNBEAT_LISTEN`.
  `/readyz` checks the database through the listener's own connections, so it fails while RPC and
  console requests hold them all: use it for readiness, and `/healthz` for liveness. For workers,
  run `<binary> health` (succeeds when a local worker has heartbeated recently).
- **Graceful shutdown and crashes**: on `SIGTERM`, workers stop claiming, wait for running tasks
  within `Settings::shutdown_within` minus `time_to_stop` minus 5 s, ask remaining tasks to stop
  (`run.asked_to_stop()`), kill their process groups after `time_to_stop`, and release unfinished
  runs back to the queue. Match `Settings::shutdown_within` to your platform's SIGTERM-to-SIGKILL
  timeout.
- **Crashes**: when a worker dies (`SIGKILL` or OOM), the reaper takes its runs back about 15 seconds
  after `Settings::lease` (default 3 min) runs out. A run whose function had not started goes back to
  the queue. One whose function had started counts a failed attempt: it runs again while the task has
  `retries` left, and otherwise ends as failed. The default is no retries. A run's
  process, and the program of a `run_program` step, die with the worker, but processes these started do
  not: run workers in a container or a systemd unit, which stops everything in it, so none is left
  beside the next try.
- **Database failover**: servers and workers go on by themselves once they can connect again. When the
  old host vanishes without closing its connections, what waited for its answer gives up after at most
  75 s of silence and logs a warning. A running function goes on as long as a heartbeat gets through
  within `Settings::lease`, but `run.checkpoint` returns an error after 10 s without an answer. An
  `InAppClient` call has no time limit of its own: put one around it.
- **systemd**: set `KillMode=mixed`, and `TimeoutStopSec` to at least `Settings::shutdown_within`, so only
  the worker gets SIGTERM and stops its runs itself. With the default `KillMode=control-group`, the
  programs that tasks started are stopped at once and their runs fail.
- **Containers and PID 1**: when a worker runs as PID 1, it reaps killed run process groups itself
  so interrupted `run_program` subprocesses do not stay zombies. Running containers with an init
  process (`docker --init`, ECS `initProcessEnabled`, or `tini`) is still recommended for PID 1
  signal forwarding and any subprocess that starts its own process group.
- **Migrations**: by default, roles apply pending `downbeat` schema migrations on start under an
  advisory lock. To migrate in a separate deploy step instead, set
  `.migrations(Migrations::Manual)` on the definition and run `<binary> migrate` before deploying.
  `InAppClient::connect` migrates by default too. Concurrent index migrations (`CREATE`/`DROP INDEX
  CONCURRENTLY`) do not block normal reads or writes, but Postgres waits for every open transaction
  in the same database (including unrelated tables) to finish before completing them; additive
  migrations can safely run while the previous build is still up: when long queries share the
  database, run `<binary> migrate` before stopping the old server so schedules keep firing. A schema
  made by downbeat 0.2 or older cannot be upgraded, and is refused: drop the `downbeat` schema,
  which deletes its runs and history, and migrate again.
- **Deploying a new version**: stop the old server before the new one starts (on ECS, a minimum healthy
  percent of 0 and a maximum of 100). Due schedules wait and run late: each runs its newest missed
  time, unless that time's latest start has passed. Servers of two versions running at once share the
  schedules, so a deploy that changes a schedule's time or switches a task on can lose a run, and a
  backfill the old version cannot run fails. Stop the old worker first too when a queue's slots must
  not double.
- **Database privileges**: migrating an empty database needs `CREATE` on the database. Once the schema
  is up to date, a role needs only `USAGE` on the `downbeat` schema and `SELECT`, `INSERT`, `UPDATE`
  and `DELETE` on its tables.
- **Retention**: finished runs are kept for each task's `keep_runs_for` (default 30 days) after the last
  run in their chain ends, and those of tasks no longer in the product for at least 90 days. A task's
  latest success is always kept. Audit rows are kept a year, idempotency keys 7 days, and ended
  backfills and past overrides 30 days.
- **Observability**: workers log one `run ended` line for each run they end, with its id, task, status
  and duration. Attach `.on_event(callback)` to the definition for finished runs and engine events;
  `Event::needs_attention` says which should alert someone, and the table of what alerts is the
  [`events` module's doc](../crates/downbeat/src/events.rs). Add
  `.log_link("https://logs.example/runs/{run_id}")` to link runs in the console.
