# Configuration reference

A server is configured at start by flags and `DOWNBEAT_*` environment variables; there are no
configuration files. Each is read once at start; to change one, restart the server. Everything else
(jobs, schedules, policies, timings) is code in your product's definition.

Every command refuses to start when the environment holds a `DOWNBEAT_` variable it does not read,
naming it, so a misspelt setting fails at start instead of being ignored. The retired
`DOWNBEAT_CALLERS` and `DOWNBEAT_CONSOLE` are refused with the variables that replace them named.
The names are listed in
[`crates/downbeat/src/env.rs`](../../crates/downbeat/src/env.rs).

## API keys

| Variable | Flag | Meaning |
| --- | --- | --- |
| `DOWNBEAT_API_KEYS` | `--api-keys` | Every program that may call the [RPC](rpc.md), as `name=<sha256>` items separated by commas: its name and the SHA-256 of its key as 64 hex digits, so the server never holds a key itself. |

```sh
DOWNBEAT_API_KEYS=billing-service=<64 hex digits>,ops-dashboard=<64 hex digits>
```

- Make a key and its item with [`<binary> keygen --name <name>`](cli.md#keygen).
- Whitespace around an item and empty items are ignored. Names and hashes must each be unique. An
  item without `=`, or a hash that is not 64 hex digits, is refused; the refusal never shows the
  item, in case a key was pasted in its place.
- The audit records what a program does under its key's name. Every key may call every method.
- To cut a program off, remove its item and restart. To rotate a key, add a second item with the
  new key, switch the program to it, then remove the old item.
- `--listen` needs API keys, the console, or `--local`. With the console and no API keys, every RPC
  call is refused.
- A server started with `--local` trusts one key, named `local`: the published development key
  `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`.

## The console

Setting `DOWNBEAT_CONSOLE_URL` turns the console on, on the `--listen` address; a console variable
set without it is refused. People sign in with OpenID Connect, and whoever the sign-in admits may do
everything in the console. The console keeps no tables: a session is an encrypted cookie. Checked
in [`crates/downbeat/src/console/config.rs`](../../crates/downbeat/src/console/config.rs).

| Variable | Flag | Required | Default | Meaning |
| --- | --- | --- | --- | --- |
| `DOWNBEAT_CONSOLE_URL` | `--console-url` | Yes | | The address people reach the console at. Sign-in redirects back to `<url>/auth/callback`. A trailing `/` is removed. Must be `https`, or `http` on a loopback host such as `127.0.0.1` or `localhost`; there the cookies go without `Secure` and the `__Host-` prefix. |
| `DOWNBEAT_OIDC_ISSUER` | `--oidc-issuer` | Yes | | The OpenID Connect issuer. Its configuration is discovered from `<issuer>/.well-known/openid-configuration` at start. |
| `DOWNBEAT_OIDC_CLIENT_ID` | `--oidc-client-id` | Yes | | The console's client ID at the provider. |
| `DOWNBEAT_OIDC_CLIENT_SECRET` | none | Yes | | The client secret. Environment only. |
| `DOWNBEAT_COOKIE_KEY` | none | Yes | | The key the session and sign-in cookies are encrypted with: 64 random bytes in base64, such as `openssl rand -base64 64` prints. Environment only; a refusal never shows it. Every server behind one console URL needs the same key. Changing it ends every session. |
| `DOWNBEAT_ALLOWED_DOMAINS` | `--allowed-domains` | One of the two | | People whose email is in one of these domains (comma-separated) may sign in. |
| `DOWNBEAT_ALLOWED_GROUPS` | `--allowed-groups` | One of the two | | People in one of these provider groups (comma-separated) may sign in. |
| `DOWNBEAT_GROUPS_CLAIM` | `--groups-claim` | No | `groups` | The identity token claim that lists a person's groups, as an array of strings. |
| `DOWNBEAT_SESSION_IDLE_HOURS` | `--session-idle-hours` | No | `12` | A session ends after this long without use. |
| `DOWNBEAT_SESSION_ABSOLUTE_HOURS` | `--session-absolute-hours` | No | `168` (7 days) | A session ends this long after sign-in, whatever its use. |

### Sign-in log

The server's log records sign-ins and sign-outs: `sign_in` and `sign_out` at `info`, and
`sign_in_refused` with its reason at `warn`, each with the `actor` when known. What people do to
jobs is in the audit, under their email.

### Local mode

A server started with `--local` serves the console without sign-in and conflicts with
`DOWNBEAT_CONSOLE_URL`: every request is the stand-in person `local@localhost`, and only requests to
this machine's own names on the listening port are answered. It needs no cookie key. See
[`--local`](cli.md#scheduler).
