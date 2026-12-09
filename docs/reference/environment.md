# Environment reference

For anyone looking up a setting. Every setting of a downbeat process is a `DOWNBEAT_` environment
variable; this page lists each one downbeat reads, with the commands that read it, its default and
its checks. The command line holds only what one command acts on ([Command line](cli.md)). How to set up a deployment
with them is in [Deploy](../run/deploy.md) and [Console setup](../run/console.md).

- A process reads its variables once, at start; to change one, restart it.
- A value it cannot read is refused at start, naming the variable but never its value.
- Every command refuses to start when the environment holds a `DOWNBEAT_` variable that is not on
  this page, naming it, so a misspelt setting fails at start instead of being ignored. Name your
  product's own variables without that prefix.
- Everything else (tasks, schedules, limits, timings) is code in the product's definition.
- The names are listed in [`crates/downbeat/src/env.rs`](../../crates/downbeat/src/env.rs).

## Every role

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_DATABASE_URL` | `server`, `worker`, `migrate`, `health` | Required | The product's Postgres ([version](../run/deploy.md#roles)). The engine's tables are in its `downbeat` schema. |
| `DOWNBEAT_CONNECTIONS` | `server`, `worker` | 8, plus one for every two slots, at most 40 | The most connections the engine's pool opens; at least 1. A worker's heartbeats use two more of their own. See [Sizing](../run/sizing.md#connections). |
| `DOWNBEAT_LOG_FORMAT` | every command | Text | `json` for JSON log lines. Logs go to standard error; `RUST_LOG` filters them (default `info,sqlx=warn`). A command that stops with an error says it once: as `error: …` in text, or as an `ERROR` log line in JSON. |

## The listener and API keys

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_LISTEN` | `server` | Off | Where to serve the API (`POST /rpc`), `/healthz`, `/readyz` and the console, such as `0.0.0.0:7400`. Plain HTTP; put a proxy that terminates TLS in front ([Deploy](../run/deploy.md#the-listener-and-tls)). Needs `DOWNBEAT_API_KEYS` or the console. |
| `DOWNBEAT_LOCAL` | `server`, `start` | `false` | `true` or `false`. For trying downbeat out on one machine: no sign-in and a published key. See [below](#downbeat_local). |
| `DOWNBEAT_API_KEYS` | `server` | None | The programs that may call the API, as `name=<sha256>` items separated by commas: each program's name and the SHA-256 of its key as 64 hex digits, so the server never holds a key. |

```sh
DOWNBEAT_API_KEYS=billing-service=<64 hex digits>,ops-dashboard=<64 hex digits>
```

- [`<binary> keygen --name <name>`](cli.md#keygen) prints a new key and its item.
- Whitespace around an item and empty items are ignored. Names and hashes must each be unique. An
  item without `=`, without a name, or with a hash that is not 64 hex digits is refused; the refusal never shows the
  item, in case a key was pasted in its place.
- Every key may call every method. The audit records what a program does under its key's name.
- To cut a program off, remove its item and restart. To rotate a key, add a second item with the
  new key, switch the program to it, then remove the old item.
- With the console on and no API keys, every API call is refused.
- `DOWNBEAT_LOCAL=true` trusts one key instead, named `local`: the published development key
  `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`. Any `DOWNBEAT_API_KEYS` is ignored then.

### `DOWNBEAT_LOCAL`

`DOWNBEAT_LOCAL=true` is for trying downbeat out only.

- A server listens on `127.0.0.1:7400`, or on `DOWNBEAT_LISTEN`, which must then be a loopback
  address.
- Its API trusts one published key, `downbeat_local_development_key`.
- Its console skips sign-in. Every visitor is one stand-in person, `local@localhost`.
- The console answers only requests whose `Host` is `127.0.0.1`, `localhost` or `[::1]` on that
  port, so another site cannot reach it through the browser.
- `start` calls such a server with that key, at `DOWNBEAT_SERVER_URL` or `http://127.0.0.1:7400`.
- It is refused with `DOWNBEAT_CONSOLE_URL`.

## Calling a server

[`<binary> start`](cli.md#start) reads these to call a running server's API. It needs neither
with `DOWNBEAT_LOCAL=true`.

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_SERVER_URL` | `start` | Required | The server to call, such as `https://downbeat.internal`. Plain `http` only to this machine, because the key crosses the network. |
| `DOWNBEAT_API_KEY` | `start` | Required | A key the server's `DOWNBEAT_API_KEYS` trusts, as `keygen` prints it. Environment only, and never shown, so it stays out of shell history; a task function's child process does not get it. |

## The console

Setting `DOWNBEAT_CONSOLE_URL` turns the console on, on the `DOWNBEAT_LISTEN` address. Every other
variable here is refused without it. Setup and sign-in rules are in [Console setup](../run/console.md).

| Variable | Required | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_CONSOLE_URL` | Yes | | The address people reach the console at. Sign-in redirects back to `<url>/auth/callback`. A trailing `/` is removed. Must be `https`, or `http` on a loopback host such as `127.0.0.1` or `localhost`. Refused with `DOWNBEAT_LOCAL=true`. |
| `DOWNBEAT_OIDC_ISSUER` | Yes | | The OpenID Connect issuer. Its configuration is discovered from `<issuer>/.well-known/openid-configuration` at start. |
| `DOWNBEAT_OIDC_CLIENT_ID` | Yes | | The console's client ID at the provider. |
| `DOWNBEAT_OIDC_CLIENT_SECRET` | Yes | | The client secret. Environment only, and never shown; a task function's child process does not get it. |
| `DOWNBEAT_COOKIE_KEY` | Yes | | The key the session and sign-in cookies are encrypted with: 64 random bytes in base64, such as `openssl rand -base64 64` prints. Environment only, and never shown; a task function's child process does not get it. Every server behind one console URL needs the same key. Changing it ends every session. |
| `DOWNBEAT_ALLOWED_DOMAINS` | This or the next | | People whose email is in one of these domains may sign in. Comma-separated; case does not matter. |
| `DOWNBEAT_ALLOWED_GROUPS` | This or the one above | | People in one of these provider groups may sign in. Comma-separated. |
| `DOWNBEAT_GROUPS_CLAIM` | No | `groups` | The identity token's claim that lists a person's groups, as an array of strings or one string (such as Google's `hd`). |
| `DOWNBEAT_SESSION_IDLE_HOURS` | No | `12` | A session ends after this many hours without use. From 1 to 8760 (a year). |
| `DOWNBEAT_SESSION_ABSOLUTE_HOURS` | No | `168` (7 days) | A session ends this many hours after sign-in, whatever its use. From 1 to 8760 (a year). |

## Workers

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_QUEUES` | `worker`, `server worker` | `default=4` | The queues the worker claims from and their slots, as `name=slots` items separated by commas, such as `heavy=1,default=8`. Each name has only ASCII letters, digits, `_` and `-`, as a task's `queue` does, and each queue needs at least one slot. The worker logs a warning for a queue that no task in its build uses, such as a misspelt one, and still serves it, because another build's tasks may use it during a rollback or a rolling deploy. A `server` without `worker` does not read it. See [Sizing](../run/sizing.md) and [queues](../build/limits.md#queues). |
| `DOWNBEAT_BUILD` | `worker` | `<binary name>@<modification time in Unix seconds>` | The build label recorded with each call of a function, shown with the run's calls and with the queue's workers. |
| `DOWNBEAT_CHILD_FD` | child processes | | Internal. A worker sets it on the child processes it starts; never set it yourself. |
