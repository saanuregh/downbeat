# 7. The RPC and the client

Programs control a scheduler through its RPC: JSON-RPC 2.0 on `POST /rpc`, on the scheduler's
`--listen` address. It has one method for every operation the [console](06-console.md) offers,
and both call the same code. Every method is listed in the [RPC reference](../reference/rpc.md).

There are three ways to start a job from code:

| From | Use | Goes through |
| --- | --- | --- |
| A job function | `run.start(job, input)` | The worker, which writes the run |
| Other code in your product's binary | `InAppClient` | The engine's tables directly; no key needed |
| Any other program | `downbeat::rpc::Client` (Rust), or a JSON-RPC call with a bearer key (any language) | The RPC |

All three check the input against the job's type before anything is stored, apply
[the same-work rules](03-pipelines.md#the-same-work-is-done-once), and record who asked.

## Start options

Every way of starting takes the same options. In Rust they are the same methods, on `InAppClient`'s
start, on `run.start`, on `Client::start` and on the RPC's `StartRequest`; through JSON they are the fields of
`StartRequest`:

| Method | Effect |
| --- | --- |
| `.priority(n)` | The run's priority in its queue (an `i16`), in place of the job's. |
| `.not_before(at)` | The run waits in the queue until this time. |
| `.dry_run()` | A dry run; only a job with `supports_dry_run` accepts one. |
| `.without_children()` | Nothing linked starts when the run ends. |
| `.even_if_queued()` | Create a run even when the same work is already queued. |
| `.ignore_conditions()` | Run even when `only_if`, needs, `if_changed` or `latest_date_only` would skip it. |
| `.for_date(date)` | For a [dated job](02-jobs.md#dated-jobs), the date the run is for, in place of the latest valid date (or, from `run.start`, the calling run's date). For an undated job the RPC refuses it; `run.start` and `InAppClient` ignore it. |
| `.timeout(duration)`, `.no_timeout()` | A timeout for this run only, in whole seconds, or none. |

Any of them except `.priority(n)` and `.for_date(date)` makes the request deliberate, so it never
joins queued work. A date is part of what the same work is, so a start joins only a queued run
for the same date. Every start answers a `Started`: `New(run_id)`, `Joined(run_id)` when the same
work was already queued, or `Repeated(run_id)` when the request was made before.

## Serving the RPC

A scheduler serves the RPC when started with `--listen <address>` and `--callers <file>`. The
callers file lists each program that may call it, by name and the SHA-256 of its key, so the
scheduler never holds a key itself. See the
[configuration reference](../reference/configuration.md#the-callers-file).

```toml
[[caller]]
name = "billing-service"
key_sha256 = "<64 hex digits>"
```

`<binary> keygen --name billing-service` prints a new random key and the entry that trusts it.
Give the key to the program and keep it secret; add the entry to the callers file.

- **Any caller may call every method.** There are no scopes: a key is trust in that program.
- **The audit names the caller.** What a program does is recorded under its `name`.
- **Rotate a key by overlap.** Add a second entry with the new key, switch the program to it, then
  remove the old entry.
- Keep the RPC on a private network and encrypt the connection, with a proxy or a load balancer
  that terminates TLS. The key says who is calling; the network says who can even try.
- `--local` trusts one published development key, `downbeat::rpc::LOCAL_DEVELOPMENT_KEY`, and
  listens on this machine only.

A callers file in the format of earlier versions, whose callers signed tokens, is refused, with a
message that names the new format.

## Calls from any language

A call is one HTTP `POST /rpc` with `Authorization: Bearer <key>` and a JSON-RPC 2.0 request:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "jobs.start",
  "params": { "name": "daily_report", "request": { "for_date": "2026-11-20" }, "idempotency_key": "report-2026-11-20" }
}
```

```sh
curl -sS https://scheduler.internal:7400/rpc \
  -H "Authorization: Bearer $DOWNBEAT_KEY" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"runs.list","params":{"status":"failed","limit":20}}'
```

- Methods are named `<resource>.<verb>`, such as `runs.cancel`, `pauses.put` or
  `backfills.start`.
- `params` is an object. A field a method does not take is refused, so a typo cannot silently
  change what a call does.
- One request per call: no batches and no notifications.
- The answer has the `result`, or an `error` with a `code`, a `message` sentence and, for an error
  of the operation itself, an error word such as `not_found` in `data.code`. The
  [RPC reference](../reference/rpc.md) lists the codes.
- A call without a valid key is answered with HTTP 401 and a JSON-RPC error; every other answer is
  HTTP 200.
- Health checks (`/healthz`, `/readyz`) need no key.

## `downbeat::rpc::Client`

A Rust program outside your binary calls the RPC with `downbeat::rpc::Client`. Each call is one
`Request` variant; `call_as` decodes the result:

```rust
use downbeat::rpc::types::{StartRequest, Started};
use downbeat::rpc::{Client, Request};

let scheduler = Client::new("https://scheduler.internal:7400", std::env::var("DOWNBEAT_KEY")?);
let started: Started = scheduler
    .call_as(Request::JobsStart {
        name: "daily_report".into(),
        request: StartRequest::default().for_date(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap()).priority(10),
        idempotency_key: Some("report-2026-11-20".into()),
        preview: false,
    })
    .await?;
println!("{started:?}");
```

- `call` answers the result as JSON; `call_as` decodes it as the type the method documents, such
  as `Page<RunView>` for `runs.list` or `Done` for `runs.cancel`.
- **Previews.** A changing method takes `preview: true`; it then changes nothing and answers a
  `Preview` (see [previews](#previews)).
- **Errors.** `Error::Refused` carries the JSON-RPC `code` (a `Code`), the `message`, and the
  error word as an `ErrorCode`. `Error::Unreachable` means the scheduler could not be reached; the
  HTTP library's error is its `source()`.
- **No retries.** The client sends each call once. Give a start an `idempotency_key` and retry it
  yourself after a connection error: the scheduler answers the first start's run.
- **Requests and answers can grow.** Build a request with `new(…)` and a setter for each optional
  field, such as `PauseRequest::new("bad upstream data").until(end)`. The request, answer and
  error types are `#[non_exhaustive]`, so a later version can add a field or a variant without
  breaking your code.
- **Statuses and codes are enums.** A run's `status` is a `RunStatus`, its reason codes are
  `QueuedBecause`, `SkippedBecause` and `FailedBecause`, and an error word is an `ErrorCode`.
  Each has an `Unknown` variant for a word a newer scheduler sends.

### Typed job names

A product can declare the jobs its services may start, with their input types, in a small crate
those services share:

```rust
// In the shared crate. Its types derive `Serialize`; the product also derives `JobData` on them,
// for example behind a cargo feature only the product enables.
downbeat::job_name!(pub send_report: ReportRequest);
```

In the product, mark the job with the declaration it serves, so the declaration cannot drift from
it: renaming the job or changing its input then fails to compile until the shared crate follows.

```rust
#[job(serves = shared::send_report)]
async fn send_report(run: Run, request: ReportRequest) -> JobResult<()> { … }
```

A caller starts it with `Client::start`, which takes the declaration and its input type and
offers the same options as every other start:

```rust
let started = scheduler
    .start(send_report, &ReportRequest { user_id: 42 })
    .priority(10)
    .idempotency_key("report-2026-11-20")
    .await?;
```

Without the shared crate, name the job with `send_report::NAME` (from the
`downbeat::rpc::JobName` trait) in a `Request::JobsStart`, as above; use that form for a preview
too. Either way the scheduler checks the input against the job's real type and refuses one that
does not fit.

## `InAppClient`

Code inside your product's binary, such as its admin web server, starts jobs through the engine's
tables, with typed handles and no key:

```rust
let jobs = downbeat::InAppClient::connect(definition, &database_url).await?;
let started = jobs
    .start(daily_report, ())
    .for_date(date)
    .actor("admin-ui:asha")
    .idempotency_key(format!("report-{date}"))
    .await?;
match started {
    Started::New(run_id) => println!("started {run_id}"),
    Started::Joined(run_id) => println!("already queued as {run_id}"),
    Started::Repeated(run_id) => println!("asked for before, as {run_id}"),
    _ => println!("started {}", started.run_id()),
}
```

It builds the definition (using `DOWNBEAT_ENVIRONMENT`), opens a pool of four connections, and
migrates the schema, or with `Migrations::Manual` checks that it is up to date
([migrations](05-running.md#migrations)). The actor defaults to `app`. Beside the
[start options](#start-options) it takes `.actor(name)` and `.idempotency_key(key)`. It connects by URL, so it works whatever `sqlx`
version your product uses ([decision 9](../decisions.md#9-inappclient-connects-with-a-database-url)).

Connecting and starting return `downbeat::Error`, so a caller can tell a definition with
problems (`Definition`), a database it cannot reach (`Database`), a newer breaking schema
(`NewerSchema`), a schema behind it with migrating left to a separate step (`OlderSchema`), a job
not in the definition (`UnknownJob`), a dry run the job does not support
(`NoDryRun`) and an input that does not fit (`Input`) apart.

## Idempotency

A start with an idempotency key (`idempotency_key` in `jobs.start` and `schedules.run_now`, or
`.idempotency_key(…)`) stores the key beside the run it produced, in the same transaction.
Repeating the request returns that run as `Started::Repeated` and creates nothing, even if the run
has finished since.

- Keys are separate per caller and per job. Through the RPC the key's owner is the caller's name;
  through `InAppClient` it is the actor.
- Keys are kept for seven days.
- Two retries in flight at once are safe: the second waits for the first to commit, then gets its
  run.
- There is no transaction with your own database. A caller that must not lose a job writes its
  own record first, then starts the job with a key derived from that record, retrying until it
  gets an answer.

Without a key, [rule 1](03-pipelines.md#the-same-work-is-done-once) still joins a request to a
queued run for the same work, and the answer is `Started::Joined`.

## Previews

Every changing method takes `preview: true`. It changes nothing and answers
`Preview { effects, false_conditions }`: one sentence per effect, and for a start that ignores
conditions, the conditions that are false right now. The console shows the same preview before
every action.
