# Deploy

For operators who deploy and run a downbeat product. It covers the roles, the processes to run,
TLS at the proxy, shutdown timing, health checks, example service files and the known limits.

The product's own binary runs every part of downbeat, the console included. The command line
picks what each process does, and `DOWNBEAT_` environment variables set it up. Every command is in
the [command line reference](../reference/cli.md); every setting is in the
[environment reference](../reference/environment.md).

## Roles

| Role | Started with | Does |
| --- | --- | --- |
| Server | `<binary> server` | Fires schedules, drives backfills, delivers finished runs and events to `on_event`, and watches for overdue tasks. With `DOWNBEAT_LISTEN` it also serves the API, the health checks and the console. |
| Worker | `<binary> worker`, with `DOWNBEAT_QUEUES=default=8,heavy=1` | Claims runs from the queues in `DOWNBEAT_QUEUES` and runs each in a child process, with that many slots per queue. It warns at start about a queue that no task in its build uses, and still serves it. |
| Both | `<binary> server worker` | Both roles in one process. Good for development and small setups. |

- Every process with a role also runs the **reaper**. It takes back runs from workers that died,
  expires runs that waited past their expiry or their task's `start_within`, fails runs that belong
  to no deployed task, and prunes history. Several
  reapers at once are safe, so recovery never depends on one process.
- Run any number of servers and workers against one database. There is no leader: servers share
  due schedules through row locks that skip each other's rows.
- Run at least one server when the product has schedules, backfills or an `on_event` callback,
  because nothing else fires them. Run at least one worker for each queue.
- `DOWNBEAT_LOCAL=true` is for trying things out only. It trusts a published key and skips sign-in.

Each process needs:

- `DOWNBEAT_DATABASE_URL`: the product's Postgres, version 15 or newer. The engine keeps its
  tables in a `downbeat` schema.
- Your product's own deployment variable, such as `APP_ENV`, when its definition differs by
  deployment ([different deployments](../build/schedules.md#different-deployments)). Give the
  server and every worker the same value, because each builds the definition.

Every command refuses to start when the environment holds a `DOWNBEAT_` variable downbeat does not
read, so a misspelt setting fails at start instead of being ignored.

## The listener and TLS

A server with `DOWNBEAT_LISTEN=<address>` serves, on that one address:

- the API, `POST /rpc` (see [the API reference](../reference/api.md));
- `GET /healthz` and `GET /readyz`;
- the console, on every other path, when it is turned on ([Console](console.md)).

`DOWNBEAT_LISTEN` needs API keys (`DOWNBEAT_API_KEYS`) or the console, or the server refuses to start.

The listener speaks **plain HTTP**. Put a reverse proxy or load balancer in front of it that
terminates TLS, because API keys and session cookies would otherwise cross the network in clear
text. Keep the server's port on a private network that only the proxy reaches.

On the proxy:

- Serve TLS 1.3, and put the hybrid key exchange `X25519MLKEM768` first in its groups, because it
  keeps recorded traffic safe even against a future quantum computer.
- Check that a client negotiates it:

  ```sh
  openssl s_client -connect <host>:443 -groups X25519MLKEM768 </dev/null 2>&1 | grep 'Negotiated TLS1.3 group'
  ```

  It prints `Negotiated TLS1.3 group: X25519MLKEM768` when the proxy offers it. It needs an
  `openssl` that knows the group.
- People reach the console through the same proxy, at `DOWNBEAT_CONSOLE_URL`.

## Shutdown and deploy timing

On SIGTERM or Ctrl-C:

1. The worker stops claiming. The server, the reaper and the listener stop at once.
2. The worker waits for running functions to end on their own, for what steps 3 and 4 leave of
   `stop_within`: `stop_within - time_to_stop - 5 s`.
3. It asks the functions still running to stop (`run.asked_to_stop()` turns true), waits
   `time_to_stop`, then kills their process groups. A function that ends meanwhile is kept as it
   ended, except one that returns an error, which counts as interrupted, as a program's failing
   exit does.
4. It releases each remaining run straight back to the queue, so another worker can claim it
   without waiting for its lease. The run's history shows the call as interrupted. An
   interruption never counts as a failed attempt.

All four steps must fit in the time your platform allows between SIGTERM and SIGKILL. Tell
downbeat that time as `stop_within`. Every role refuses to start, and `check` fails, when
`stop_within` leaves no time for step 2.

```rust
// Waits up to 60 s for running functions: 125 s less a 60 s grace and 5 s to release runs.
definition.settings(downbeat::Settings {
    stop_within: std::time::Duration::from_secs(125),
    time_to_stop: std::time::Duration::from_secs(60),
    ..downbeat::Settings::DEFAULT
});
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `heartbeat` | 15 s | How often a worker renews the leases of its runs. |
| `lease` | 3 min | How long a run stays owned without a renewal. At least two heartbeats, or `check` fails. |
| `time_to_stop` | 10 s | How long a function has to stop after it is asked to, before it is killed. A task may set its own ([task settings](../build/limits.md)). In a shutdown it still gets at most this one. |
| `stop_within` | 30 s | The time the platform allows between SIGTERM and SIGKILL. |
| `poll` | 1 s | How often servers and worker slots look for work. |
| `watch_every` | 30 s | How often a server checks watched tasks for overdue runs. |
| `child_ready_within` | 60 s | How long a new child process has to build the definition and report ready before it is killed. |
| `ok_after_stop` | `OkAfterStop::Succeeded` | How an `Ok` returned after a shutdown asked the function or program to stop ends: `Succeeded` keeps it; `Stopped` drops it and its output and puts the run back in the queue, as for one that did not stop in time. A timeout or a cancel decides the ending either way. `check` prints it when it is `Stopped`. |

The settings apply to every queue.

### Long tasks and deploys

A long task cannot finish inside a short stop window, so every deploy of its worker interrupts
it. That is cheap when the task saves checkpoints: the run goes back to the queue, a new worker
claims it, and the function continues from `run.last_checkpoint()`. A run's `interruptions`
count, in the API and the console, shows a task that never gets to finish. You can also deploy the
workers of heavy queues less often.

### A worker that dies

When a worker dies without a clean shutdown, its runs wait until their lease has expired, plus ten
seconds; then the reaper takes them back. A run whose
function had started counts the lost call as a crash: it gets another attempt only when its task has
`retries` left and its `retry_on` lists `Crash`, as it does by default, and otherwise fails as
`crash`. With the default limits (no retries), the first lost worker fails the run. `on_event` receives `WorkerLost`.

## Health checks

| Check | How |
| --- | --- |
| Server alive | `GET /healthz` on the server's `DOWNBEAT_LISTEN` address. Answers `{"ok": true}`. Needs no key. |
| Server ready | `GET /readyz`. Answers `{"ok": true}` while the database answers; otherwise 503 with `{"error": "database", "message": …}`, or 500 with `internal` for an error retrying cannot help. |
| Worker alive | `<binary> health`, run on the worker's machine or in its container. It succeeds when a worker on this host has refreshed its row within two heartbeats. A worker is matched to the host by the host name in its worker id. It needs `DOWNBEAT_DATABASE_URL`. |

Workers serve no HTTP.

## Example service files

### systemd

A product binary named `market`, run as one server, which also serves the console, and one
worker. Adapt the paths, users and queues.

```ini
# /etc/systemd/system/market-server.service
[Unit]
Description=market: downbeat server
After=network-online.target

[Service]
User=market
# DOWNBEAT_DATABASE_URL, APP_ENV, DOWNBEAT_LISTEN=10.0.0.5:7400, DOWNBEAT_API_KEYS
# and the console's variables, with its two secrets, DOWNBEAT_OIDC_CLIENT_SECRET and
# DOWNBEAT_COOKIE_KEY.
EnvironmentFile=/etc/market/server.env
ExecStart=/usr/local/bin/market server
Restart=always

[Install]
WantedBy=multi-user.target
```

```ini
# /etc/systemd/system/market-worker.service
[Unit]
Description=market: downbeat worker
After=network-online.target

[Service]
User=market
# DOWNBEAT_DATABASE_URL, APP_ENV and DOWNBEAT_QUEUES=default=8,heavy=1.
EnvironmentFile=/etc/market/worker.env
ExecStart=/usr/local/bin/market worker
# Only the worker gets SIGTERM, so it drains and stops its runs itself; anything still alive
# after the timeout is killed. The timeout must exceed the definition's stop_within (30 s).
KillMode=mixed
TimeoutStopSec=40
Restart=always

[Install]
WantedBy=multi-user.target
```

Keep the environment files readable by the service's user only, because they hold the console's
secrets.

### Docker Compose

One server and two workers from the same `market` image: one worker for the `default` queue, one
sized for the `heavy` queue. Postgres is included so the file runs on its own; in production,
drop it and point `DOWNBEAT_DATABASE_URL` at your database.

```yaml
# compose.yaml
services:
  postgres:
    # Pin the major version you run, such as postgres:<major>, so a pull never upgrades it.
    image: postgres
    environment:
      POSTGRES_USER: market
      POSTGRES_PASSWORD: market
    volumes: [postgres:/var/lib/postgresql]
    healthcheck:
      test: ["CMD", "pg_isready", "-U", "market"]
      interval: 2s

  server:
    image: market:latest
    command: ["server"]
    environment:
      DOWNBEAT_DATABASE_URL: postgres://market:market@postgres/market
      APP_ENV: production
      DOWNBEAT_LISTEN: 0.0.0.0:7400
      # name=<sha256> items, as `market keygen --name <name>` prints them.
      DOWNBEAT_API_KEYS: ${DOWNBEAT_API_KEYS}
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

  worker:
    image: market:latest
    command: ["worker"]
    environment:
      DOWNBEAT_DATABASE_URL: postgres://market:market@postgres/market
      APP_ENV: production
      DOWNBEAT_QUEUES: default=8
    # Reaps the processes that programs leave behind.
    init: true
    # Compose sends SIGTERM to the worker only; it drains and stops its runs itself. The grace
    # period must exceed the definition's stop_within (30 s).
    stop_grace_period: 40s
    healthcheck:
      test: ["CMD", "market", "health"]
      interval: 30s
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

  worker-heavy:
    image: market:latest
    command: ["worker"]
    environment:
      DOWNBEAT_DATABASE_URL: postgres://market:market@postgres/market
      APP_ENV: production
      DOWNBEAT_QUEUES: heavy=1
    init: true
    stop_grace_period: 40s
    # One slot, so this limit is the task's own memory and CPU.
    mem_limit: 4g
    cpus: 2
    healthcheck:
      test: ["CMD", "market", "health"]
      interval: 30s
    depends_on:
      postgres: { condition: service_healthy }
    restart: always

volumes:
  postgres:
```

- Every service runs the same binary; only the command picks the role. Each role migrates the
  schema when it starts, unless the definition leaves that to a [separate step](upgrades.md), so
  the order they start in does not matter.
- Add workers with `docker compose up --scale worker=3`; they share the queue's runs. Run a
  second server the same way when one should survive the other's restart.
- The server's port is not published. Reach it through a proxy that terminates TLS
  ([above](#the-listener-and-tls)).

### Kubernetes

- Set `terminationGracePeriodSeconds` above `stop_within`.
- Give workers an exec liveness probe that runs `market health`.
- Point the server's readiness probe at `GET /readyz` and its liveness probe at `GET /healthz`.

## Known limits

- **Linux only**, because workers rely on process groups, the parent-death signal and `/proc`.
- **What a function leaves running ends with its run.** Every function run has a child process of
  its own, killed with its process group when the run ends, so tokio tasks, threads and processes the
  function left behind cannot touch the next run. A function should still await what it spawns,
  because what is left is killed, not finished.
- **A program's background processes** end when its run's call ends, and only if they stayed in
  its process group. A program that detaches them is not contained; run such a worker in a
  container whose teardown kills everything inside.
- **Only task functions run in children.** The product code that prepares a run runs in the
  worker itself, guarded and bounded by the run's timeout; which code
  that is is in [rule 10.1 of the specification](../engine/spec.md#10-child-processes-and-limits).
  A panic there fails the run as `panic`. Code that hangs fails the run at its timeout but holds a
  worker thread until it returns. Code that aborts the process, such as a stack overflow, stops
  the worker; the reaper then takes its runs back.
- **No sandbox.** Every child runs as the same operating-system user, with the same credentials.
- **No per-task memory or CPU limit** inside a worker; see [Sizing](sizing.md#memory-limits).
