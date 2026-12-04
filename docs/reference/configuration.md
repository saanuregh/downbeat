# Configuration reference

Two files configure a scheduler at runtime. Both are TOML, and both reject unknown fields, so a
typo fails at start instead of silently widening or narrowing access. Each is read once at start;
to change one, edit it and restart the scheduler. Everything else (jobs, schedules, policies,
timings) is code in your product's definition.

## The callers file

Read by a scheduler started with `--callers <file>` (or `DOWNBEAT_CALLERS`). It lists every
program that may call the [RPC](rpc.md), by name and the SHA-256 of its key, so the scheduler
never holds a key itself. Source:
[`crates/downbeat/src/rpc/callers.rs`](../../crates/downbeat/src/rpc/callers.rs).

```toml
[[caller]]
name = "billing-service"
key_sha256 = "<64 hex digits, as keygen prints them>"

[[caller]]
name = "ops-dashboard"
key_sha256 = "<64 hex digits>"
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `[[caller]]` | table, repeated | No | One program that may call the RPC. With none, every call is refused. |
| `caller.name` | string | Yes | The caller's name. The audit records what it does under this name. Must be unique. |
| `caller.key_sha256` | string | Yes | The SHA-256 of the caller's key, as 64 hex digits. Must be unique. |

- Make a key and its entry with [`<binary> keygen --name <name>`](cli.md#keygen).
- Every caller may call every method.
- To cut a caller off, remove its entry and restart. To rotate a key, add a second caller with
  the new key, switch the program to it, then remove the old entry.
- A file in the format of earlier versions, with `audience` or a caller with `keys`,
  `max_scope` or `acts_for_people`, is refused with a message naming this format.
- A scheduler started with `--local` reads no callers file. It trusts one caller, `local`, with
  the published development key `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`.

## The console file

Read by a scheduler started with `--console <file>` (or `DOWNBEAT_CONSOLE`). It says where people
reach the console, how they sign in with OpenID Connect, and how long a session lasts. Whoever the
sign-in admits may do everything in the console. Source:
[`crates/downbeat/src/console/config.rs`](../../crates/downbeat/src/console/config.rs).

Secrets are never in this file: the client secret and the cookie key come from the environment
variables `client_secret_env` and `cookie_key_env` name. The console keeps no tables: a session is
an encrypted cookie.

```toml
public_url = "https://jobs.example.com"
cookie_key_env = "DOWNBEAT_COOKIE_KEY"
session_idle_hours = 12
session_absolute_hours = 168

[sign_in]
issuer = "https://login.example.com"
client_id = "downbeat"
client_secret_env = "DOWNBEAT_OIDC_SECRET"
allowed_domains = ["example.com"]
allowed_groups = ["job-operators"]
groups_claim = "groups"
```

### Top level

| Field | Type | Required | Default | Meaning |
| --- | --- | --- | --- | --- |
| `public_url` | string | Yes | | The address people reach the console at. Sign-in redirects back to `<public_url>/auth/callback`. A trailing `/` is removed. Must be `https`, or `http` on a loopback host such as `127.0.0.1` or `localhost`; there the cookies go without `Secure` and the `__Host-` prefix. |
| `cookie_key_env` | string | Yes | | The name of the environment variable that holds the key the session and sign-in cookies are encrypted with: 64 random bytes in base64, such as `openssl rand -base64 64` prints. The scheduler refuses to start when it is not set or is not 64 bytes. Every scheduler behind one `public_url` needs the same key. Changing it ends every session. |
| `session_idle_hours` | integer | No | `12` | A session ends after this long without use. |
| `session_absolute_hours` | integer | No | `168` (7 days) | A session ends this long after sign-in, whatever its use. |
| `[sign_in]` | table | Yes | | How people sign in. |

### `[sign_in]`

| Field | Type | Required | Default | Meaning |
| --- | --- | --- | --- | --- |
| `issuer` | URL | Yes | | The OpenID Connect issuer. Its configuration is discovered from `<issuer>/.well-known/openid-configuration` at start. |
| `client_id` | string | Yes | | The console's client id at the provider. |
| `client_secret_env` | string | Yes | | The name of the environment variable that holds the client secret. The scheduler refuses to start when it is not set. |
| `allowed_domains` | array of strings | One of the two must be non-empty | `[]` | People whose email is in one of these domains may sign in. |
| `allowed_groups` | array of strings | | `[]` | People in one of these provider groups may sign in. |
| `groups_claim` | string | No | `"groups"` | The identity token claim that lists a person's groups, as an array of strings. |

### Sign-in log

The scheduler's log records sign-ins and sign-outs: `sign_in` and `sign_out` at `info`, and
`sign_in_refused` with its reason at `warn`, each with the `actor` when known. What people do to
jobs is in the audit, under their email.

### Local mode

A scheduler started with `--local` reads no console file. The console has no sign-in: every
request is the stand-in person `local@localhost`, and only requests to this machine's own names
on the listening port are answered. It needs no cookie key. See
[`--local`](cli.md#scheduler).
