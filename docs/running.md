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
- You can run multiple servers and workers against one Postgres database with no leader election.
- Every command refuses to start if an unrecognized `DOWNBEAT_*` variable is set, so typos fail
  immediately. Do not use the `DOWNBEAT_` prefix for your own product variables.
- If `definition()` varies by environment (e.g. `APP_ENV`), pass the same value to every `server`
  and `worker` process because each builds the definition independently.

## Core environment variables

| Variable | Read by | Default | Purpose |
| --- | --- | --- | --- |
| `DOWNBEAT_DATABASE_URL` | `server`, `worker`, `migrate`, `health` | Required | `postgres://` or `postgresql://` URL of a Postgres 15+ database (`downbeat` schema): host, port, user, database, and options such as `?sslmode=verify-full&sslrootcert=/certs/ca.pem`. |
| `DOWNBEAT_DATABASE_PASSWORD` | `server`, `worker`, `migrate`, `health` | None | The database password, taken exactly as written (no URL-encoding), so it can come from an existing secret; a trailing newline counts as part of it. Read only from the environment. |
| `DOWNBEAT_QUEUES` | `worker`, `server worker` | `default=4` | Comma-separated `queue=slots` list (e.g. `default=8,heavy=1`). |
| `DOWNBEAT_LISTEN` | `server` | Off | Bind address for `POST /rpc`, `/healthz`, `/readyz`, and the console (e.g. `0.0.0.0:7400`). Needs `DOWNBEAT_API_KEYS` or the console. |
| `DOWNBEAT_API_KEYS` | `server` | None | Comma-separated `name=<sha256>` entries from `<binary> keygen --name <name>`. |
| `DOWNBEAT_LOCAL` | `server`, `start` | `false` | Local development only: binds loopback, skips console sign-in, trusts `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`. Refused with `DOWNBEAT_CONSOLE_URL`. |
| `DOWNBEAT_CONNECTIONS` | `server`, `worker` | `8 + slots/2` (max 40) | Max engine Postgres pool connections. |
| `DOWNBEAT_LOG_FORMAT` | all | Text | Set to `json` for structured logs on stderr (filter with `RUST_LOG`). |

downbeat takes its Postgres settings only from these two variables:

- Give the password in one place: in the URL (`postgres://engine:secret@db/product`) or in
  `DOWNBEAT_DATABASE_PASSWORD`. Both at once is refused.
- Every command that connects refuses to start while a libpq variable the database library would
  read is set: `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`, `PGHOSTADDR`, `PGPASSWORD`, `PGSSLMODE`,
  `PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY`, `PGAPPNAME`, `PGOPTIONS`, `PGPASSFILE`. `~/.pgpass` is
  never read.
- A server older than Postgres 15 is refused when downbeat connects.

## Console and TLS

The server listener speaks **plain HTTP**. Terminate TLS at a reverse proxy or load balancer in
front of `DOWNBEAT_LISTEN` and keep the server port on a private network.

Setting `DOWNBEAT_CONSOLE_URL` enables the web console with OpenID Connect sign-in:

- `DOWNBEAT_CONSOLE_URL` — public HTTPS URL (redirect URI is `<url>/auth/callback`).
- `DOWNBEAT_OIDC_ISSUER`, `DOWNBEAT_OIDC_CLIENT_ID`, `DOWNBEAT_OIDC_CLIENT_SECRET` — OIDC provider
  configuration (RS256 ID tokens required).
- `DOWNBEAT_COOKIE_KEY` — 64 random bytes in base64 (`openssl rand -base64 64`), shared across all
  servers behind the same console URL.
- `DOWNBEAT_ALLOWED_DOMAINS` and/or `DOWNBEAT_ALLOWED_GROUPS` — who may sign in (optional
  `DOWNBEAT_GROUPS_CLAIM`, `DOWNBEAT_SESSION_IDLE_HOURS`, `DOWNBEAT_SESSION_ABSOLUTE_HOURS`).

To keep console secrets out of task code, run `server` and `worker` as separate processes and pass
console variables only to `server`.

## Health, shutdown, and migrations

- **Health checks**: `server` exposes `GET /healthz` and `GET /readyz` on `DOWNBEAT_LISTEN`. For
  workers, run `<binary> health` (succeeds when a local worker has heartbeated recently).
- **Graceful shutdown and crashes**: on `SIGTERM`, workers stop claiming, wait for running tasks
  within `Settings::stop_within` minus `time_to_stop` minus 5 s, ask remaining tasks to stop
  (`run.asked_to_stop()`), kill their process groups after `time_to_stop`, and release unfinished
  runs back to the queue. Match `Settings::stop_within` to your platform's SIGTERM-to-SIGKILL
  timeout. On an unclean crash (`SIGKILL` or OOM), leased runs wait for `Settings::lease` (default
  3 min) to expire before the reaper re-queues them.
- **Containers and PID 1**: when a worker runs as PID 1, it reaps killed run process groups itself
  so interrupted `run_program` subprocesses do not stay zombies. Running containers with an init
  process (`docker --init`, ECS `initProcessEnabled`, or `tini`) is still recommended for PID 1
  signal forwarding and any subprocess that starts its own process group.
- **Migrations**: by default, roles apply pending `downbeat` schema migrations on start under an
  advisory lock. To migrate in a separate deploy step instead, set
  `definition.migrations(Migrations::Manual)` and run `<binary> migrate` before deploying.
- **Observability**: attach `definition.on_event(callback)` for finished runs and engine events,
  and `definition.log_link("https://logs.example/runs/{run_id}")` to link runs in the console.
