# Environment reference

For anyone looking up a variable. It lists every `DOWNBEAT_` environment variable downbeat reads,
with its flag, the commands that read it, its default and its checks. How to set up a deployment
with them is in [Deploy](../run/deploy.md) and [Console setup](../run/console.md).

- A process reads its variables once, at start; to change one, restart it.
- A variable with a flag can be set either way; the flag wins.
- Every command refuses to start when the environment holds a `DOWNBEAT_` variable that is not on
  this page, naming it, so a misspelt setting fails at start instead of being ignored. Name your
  product's own variables without that prefix.
- Everything else (jobs, schedules, policies, timings) is code in the product's definition.
- The names are listed in [`crates/downbeat/src/env.rs`](../../crates/downbeat/src/env.rs).

## Every role

| Variable | Flag | Read by | Default | Meaning |
| --- | --- | --- | --- | --- |
| `DOWNBEAT_DATABASE_URL` | `--database-url` | `server`, `worker`, `migrate`, `health` | Required | The product's Postgres ([version](../run/deploy.md#roles)). The engine's tables are in its `downbeat` schema. |
| `DOWNBEAT_ENVIRONMENT` | `--environment` | `server`, `worker`, `run-once`, `health`, `InAppClient` | None | Which of the definition's environments this is. It selects the schedules. A worker passes it on to its child processes. `server` and `worker` require it when the definition lists environments. |
| `DOWNBEAT_CONNECTIONS` | `--connections` | `server`, `worker` | 8, plus one for every two slots, at most 40 | The most connections the engine's pool opens; at least 1. A worker's heartbeats use two more of their own. See [Sizing](../run/sizing.md#connections). |
| `DOWNBEAT_LOG_FORMAT` | | every command | Text | `json` for JSON log lines. Logs go to standard error; `RUST_LOG` filters them (default `info,sqlx=warn`). |

## The listener and API keys

| Variable | Flag | Read by | Default | Meaning |
| --- | --- | --- | --- | --- |
| `DOWNBEAT_LISTEN` | `--listen` | `server` | Off | Where to serve the API (`POST /rpc`), `/healthz`, `/readyz` and the console, such as `0.0.0.0:7400`. Plain HTTP; put a proxy that terminates TLS in front ([Deploy](../run/deploy.md#the-listener-and-tls)). Needs `DOWNBEAT_API_KEYS` or the console. |
| `DOWNBEAT_API_KEYS` | `--api-keys` | `server` | None | The programs that may call the API, as `name=<sha256>` items separated by commas: each program's name and the SHA-256 of its key as 64 hex digits, so the server never holds a key. |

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
- `--local` trusts one key instead, named `local`: the published development key
  `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`. Any `DOWNBEAT_API_KEYS` is ignored then.

## Calling a server

[`<binary> start`](cli.md#start) reads these to call a running server's API. It needs neither
with `--local`.

| Variable | Flag | Read by | Default | Meaning |
| --- | --- | --- | --- | --- |
| `DOWNBEAT_SERVER_URL` | `--server-url` | `start` | Required | The server to call, such as `https://downbeat.internal`. Plain `http` only to this machine, because the key crosses the network. |
| `DOWNBEAT_API_KEY` | None | `start` | Required | A key the server's `DOWNBEAT_API_KEYS` trusts, as `keygen` prints it. Environment only, and never shown, so it stays out of shell history; a job function's child process does not get it. |

## The console

Setting `DOWNBEAT_CONSOLE_URL` turns the console on, on the `--listen` address. Every other
variable here is refused without it. Setup and sign-in rules are in [Console setup](../run/console.md).

| Variable | Flag | Required | Default | Meaning |
| --- | --- | --- | --- | --- |
| `DOWNBEAT_CONSOLE_URL` | `--console-url` | Yes | | The address people reach the console at. Sign-in redirects back to `<url>/auth/callback`. A trailing `/` is removed. Must be `https`, or `http` on a loopback host such as `127.0.0.1` or `localhost`. Conflicts with `--local`. |
| `DOWNBEAT_OIDC_ISSUER` | `--oidc-issuer` | Yes | | The OpenID Connect issuer. Its configuration is discovered from `<issuer>/.well-known/openid-configuration` at start. |
| `DOWNBEAT_OIDC_CLIENT_ID` | `--oidc-client-id` | Yes | | The console's client ID at the provider. |
| `DOWNBEAT_OIDC_CLIENT_SECRET` | None | Yes | | The client secret. Environment only, and never shown; a job function's child process does not get it. |
| `DOWNBEAT_COOKIE_KEY` | None | Yes | | The key the session and sign-in cookies are encrypted with: 64 random bytes in base64, such as `openssl rand -base64 64` prints. Environment only, and never shown; a job function's child process does not get it. Every server behind one console URL needs the same key. Changing it ends every session. |
| `DOWNBEAT_ALLOWED_DOMAINS` | `--allowed-domains` | This or the next | | People whose email is in one of these domains may sign in. Comma-separated; case does not matter. |
| `DOWNBEAT_ALLOWED_GROUPS` | `--allowed-groups` | This or the one above | | People in one of these provider groups may sign in. Comma-separated. |
| `DOWNBEAT_GROUPS_CLAIM` | `--groups-claim` | No | `groups` | The identity token's claim that lists a person's groups, as an array of strings or one string (such as Google's `hd`). |
| `DOWNBEAT_SESSION_IDLE_HOURS` | `--session-idle-hours` | No | `12` | A session ends after this many hours without use. From 1 to 8760 (a year). |
| `DOWNBEAT_SESSION_ABSOLUTE_HOURS` | `--session-absolute-hours` | No | `168` (7 days) | A session ends this many hours after sign-in, whatever its use. From 1 to 8760 (a year). |

## Workers

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `DOWNBEAT_BUILD` | `worker` | `<binary name>@<modification time in Unix seconds>` | The build label recorded with each call of a function, shown with the run's calls and with the queue's workers. |
| `DOWNBEAT_CHILD_FD` | child processes | | Internal. A worker sets it on the child processes it starts; never set it yourself. |
