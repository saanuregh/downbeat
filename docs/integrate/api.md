# The API

For developers of other services that start tasks or read runs over HTTP, in any language. It covers
getting a key, making a call, the start options, idempotency, previews and errors. Every method,
with its params, result and errors, is in the [API reference](../reference/api.md). A Rust service
can use [the Rust client](rust-client.md) instead of writing calls by hand, and a person at a
terminal can start a task with the product's [`<binary> start`](../reference/cli.md#start).

The server serves the API on `POST /rpc`, on its `DOWNBEAT_LISTEN` address. Its protocol is JSON-RPC 2.0.
It has one method for each operation the [console](../operate/screens.md) offers, and both run the
same code.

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
- On a developer's machine, a server started with `DOWNBEAT_LOCAL=true` trusts one published key,
  `downbeat_local_development_key`, and listens on this machine only.
- An operator gives [`<binary> start`](../reference/cli.md#start) its key in `DOWNBEAT_API_KEY`.

## Make a call

A call is one HTTP `POST /rpc` with `Authorization: Bearer <key>` and one JSON request:

```sh
curl -sS https://downbeat.internal/rpc \
  -H "Authorization: Bearer $SCHEDULER_API_KEY" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"runs.list","params":{"status":"failed","limit":20}}'
```

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tasks.start",
  "params": { "name": "daily_report", "request": { "for_date": "2026-11-20" }, "idempotency_key": "report-2026-11-20" }
}
```

- Methods are named `<resource>.<verb>`, such as `tasks.start`, `runs.cancel` or `pauses.add`.
- `params` is an object. A field a method does not take is refused, so a typo cannot silently
  change what a call does.
- One request per call: no batches and no notifications.
- The answer echoes the `id` and holds the `result`, or an `error`.
- Lists answer a page: pass the previous page's `next_cursor` as `cursor` until there is none.
- `GET /healthz` and `GET /readyz` need no key.

The [conventions](../reference/api.md#conventions) give the exact limits.

## Start options

`tasks.start` takes a `request`, a `StartRequest`. Its `input` is the task's input as JSON (leave it
out for a task without one). Every way of starting a task takes the same options under the same
names: the API's JSON fields, and in Rust the setters of `StartRequest`, `Client::start`,
`InAppClient`'s start and `run.start`.

| JSON field | Rust setter | Effect |
| --- | --- | --- |
| `priority` | `.priority(n)` | The run's priority in its queue (an `i16`, higher first), in place of the task's. |
| `wait_until` | `.wait_until(at)` | The run waits in the queue until this time (RFC 3339). |
| `dry_run` | `.dry_run()` | A dry run. Only a task marked `supports_dry_run` accepts one. |
| `without_children` | `.without_children()` | Nothing linked after the task starts when the run ends. |
| `even_if_queued` | `.even_if_queued()` | Create a run even when the same work is already queued. |
| `ignore_conditions` | `.ignore_conditions()` | Run even when `only_if`, a need, `if_changed`, `latest_date_only` or the task's date rules would skip it or hold it back. |
| `timeout_seconds` | `.timeout(duration)`, `.no_timeout()` | A timeout for this run only, in whole seconds; `0` means none. |
| `for_date` | `.for_date(date)` | For a [dated task](../build/tasks.md#dated-tasks), the date the run is for (`YYYY-MM-DD`), in place of its latest ready date. The API and `InAppClient` refuse it for an undated task; `run.start` ignores it there. |

- **Deliberate starts.** Any option except `priority` and `for_date` makes the start deliberate,
  so it never joins work already queued ([the same-work rules](../build/pipelines.md#the-same-work-is-done-once)).
- A date is part of what the same work is, so a start joins only a queued run for the same date.
- Every start answers a `Started`: `new` with the new run's id, `joined` when the same work was
  already queued, or `repeated` when the same idempotency key was used before.

```json
{ "result": "joined", "run_id": "0193a4d2-7c1e-7b4a-9f00-2c4d6e8f0a1b" }
```

`schedules.run_now` takes the same request without `input`: the schedule supplies it.

## Idempotency

`tasks.start` and `schedules.run_now` take an optional `idempotency_key`. The server stores the key
beside the run it produced, in the same transaction. Repeating the start answers that run as
`repeated` and creates nothing, even when the run has finished since.

- Keys are separate per key holder and per task, and for `schedules.run_now` per schedule too.
- Keys are kept for seven days.
- Two retries in flight at once are safe: the second waits for the first to commit, then answers
  its run.
- The start shares no transaction with your own database. A service that must not lose a task
  writes its own record first, then starts the task with a key derived from that record, and
  retries until it gets an answer.

Without a key, a start that is not deliberate still joins a queued run of the same work and
answers `joined`.

## Previews

A changing method whose effect depends on the data takes `preview: true`: `tasks.start`,
`schedules.run_now`, `runs.cancel`, `runs.retry`, `runs.mark_succeeded`, `chains.cancel`,
`pauses.add`, `overrides.add` and `backfills.start`. It runs the same checks, changes nothing, and
answers a `Preview`:

- `effects`: one sentence per effect, such as which run would be retried or what a pause would
  hold back.
- `false_conditions`: for a start with `ignore_conditions`, the conditions that are false now.

The console shows the same preview before each of these actions, so a service can show its people
the same sentences. Resuming, removing an override, cancelling a backfill and checking a run now
always do one fixed thing, so they take no `preview`.

## Errors

An error answer has a numeric `code`, a sentence in `message` and, for a refusal by the operation
itself, a word in `data.code`. `code` is one of JSON-RPC's standard codes for a malformed call, or
`-32000` for every other error:

```json
{ "jsonrpc": "2.0", "id": 1,
  "error": { "code": -32000, "message": "the run has already finished", "data": { "code": "conflict" } } }
```

- A call without a valid key gets HTTP 401 with error `-32000` and `data.code` `unauthenticated`.
  Every other answer is HTTP 200.
- Branch on `data.code` (`not_found`, `conflict`, `bad_input`, `bad_request`, …), not on `code` or
  the sentence. The [error table](../reference/api.md#errors) lists every word.
- A start, retry or backfill of a task that
  [exists only in other environments](../build/tasks.md#a-task-in-some-environments-only) is
  `conflict`, `<task> runs only in production; this is staging`: no run is created, so do not retry
  it.
- `database` means the server's database could not answer just now: try again. Retry a start only
  with an idempotency key, so a start that did happen is not made twice.
- An answer may carry a word a newer server added, in a status, a reason code or `data.code`.
  Treat a word you do not know as unknown, not as an error.
