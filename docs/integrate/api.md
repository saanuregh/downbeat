# The API

For developers of other services that start tasks or read runs over HTTP, in any language. It walks
through getting a key, making a call, starting a task, idempotency, previews and errors, and lists
a dated task's dates. Every method, with its params, result and errors, is in the
[API reference](../reference/api.md). A Rust service can use [the Rust client](rust-client.md) instead of writing calls by hand, and a person at a
terminal can start a task with the product's [`<binary> start`](../reference/cli.md#start).

The server serves the API on `POST /rpc`, on the address in its `DOWNBEAT_LISTEN`. It has one
method for each operation the [console](../operate/screens.md) offers. The rules every call follows
are in the [conventions](../reference/api.md#conventions).

## Get a key

Every call carries a key. The server's operator makes one per service:

```sh
<binary> keygen --name billing-service
```

- It prints the key on the first line, and on the second the `name=<sha256>` item that trusts it.
- The operator adds the item to the server's `DOWNBEAT_API_KEYS`
  ([environment](../reference/environment.md#the-listener-and-api-keys)) and restarts it. The
  server keeps only the hash.
- Give the key to the service as a secret. Name the service's variable without the `DOWNBEAT_`
  prefix, such as `SCHEDULER_API_KEY`, because a product binary refuses any `DOWNBEAT_` variable it
  does not read.
- Every key may call every method, and the audit names the key; rotating and cutting a service
  off are on [the environment page](../reference/environment.md#the-listener-and-api-keys).
- Reach the server through the proxy that terminates TLS ([Deploy](../run/deploy.md#the-listener-and-tls)),
  because the key crosses the network in every call.
- On a developer's machine, a server started with `DOWNBEAT_LOCAL=true` trusts one published key;
  see [`DOWNBEAT_LOCAL`](../reference/environment.md#downbeat_local).
- An operator gives [`<binary> start`](../reference/cli.md#start) its key in `DOWNBEAT_API_KEY`.

## Make a call

A call is one HTTP `POST /rpc` with `Authorization: Bearer <key>` and one JSON-RPC request. This
one lists the last 20 failed runs:

```sh
curl -sS https://downbeat.internal/rpc \
  -H "Authorization: Bearer $SCHEDULER_API_KEY" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"runs.list","params":{"status":"failed","limit":20}}'
```

- The answer echoes the `id` and holds the `result`, or an `error`.
- A list answers a page: pass the previous page's `next_cursor` as `cursor` until there is none.
- A field a method does not take is refused, so a typo cannot silently change what a call does.

The [conventions](../reference/api.md#conventions) give the exact rules and limits.

## Start options

`tasks.start` starts a task. This call starts `daily_report` for one date, with an idempotency key:

```sh
curl -sS https://downbeat.internal/rpc \
  -H "Authorization: Bearer $SCHEDULER_API_KEY" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tasks.start","params":{"name":"daily_report","request":{"for_date":"2026-11-20"},"idempotency_key":"report-2026-11-20"}}'
```

It answers a `Started`: `new` with the new run's id, `joined` when the same work was already
queued, or `repeated` when the same idempotency key was used before.

```json
{ "jsonrpc": "2.0", "id": 1, "result": { "result": "joined", "run_id": "0193a4d2-7c1e-7b4a-9f00-2c4d6e8f0a1b" } }
```

The `request` holds the task's `input` and the start options, such as `priority`, `wait_until`,
`dry_run` or `ignore_conditions`. Every option, with its Rust setter, is in
[start options](../reference/api.md#start-options).

## Idempotency

Send an `idempotency_key` with every start you may retry, so a repeated start answers the first
run as `repeated` instead of starting the task twice. How keys are scoped and kept is in
[the conventions](../reference/api.md#conventions).

The start shares no transaction with your own database. A service that must not lose a task
writes its own record first, then starts the task with a key derived from that record, and retries
until it gets an answer.

## Previews

A method whose effect depends on the data takes `preview: true`. It runs the same checks, changes
nothing, and answers what the call would do. The console shows the same preview before each of
these actions, so a service can show its people the same sentences. Which methods take it, and
what a preview holds, is in [the conventions](../reference/api.md#conventions).

## Errors

Branch on the error's `data.code`, such as `not_found` or `conflict`, not on its numeric `code` or
its sentence. When it is `database`, try again. The error shape, an example and every code are in
[errors](../reference/api.md#errors).

## A dated task's dates

`tasks.get` lists a [dated task](../build/dated-tasks.md)'s last 30 dates in `recent_dates`, each
with where it stands:

| State | Meaning |
| --- | --- |
| `succeeded`, `failed`, `skipped` | How the latest finished run for the date ended. |
| `queued`, `running` | A run for the date is unfinished. |
| `missing` | No run did or decided the date's work; cancelled and expired runs, and dry runs, count as none. |
| `off` | Not one of the task's dates: its `dates` rule turns it off. |

The console uses them only to fill in a start's date. What else `recent_dates` holds is in
[the API reference](../reference/api.md#tasks-and-schedules).
