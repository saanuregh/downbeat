# 7. The control API and the client

The control API is the one HTTP interface on the scheduler. Programs use it to start jobs, and
the console uses it for everything people see and do. Every endpoint is listed in the
[HTTP API reference](../reference/http-api.md).

There are three ways to start a job from code:

| From | Use | Goes through |
| --- | --- | --- |
| A job function | `run.start(job, input)` | The worker, which writes the run |
| Other code in your product's binary | `InAppClient` | The engine's tables directly; no key needed |
| Any other program | `downbeat-client` (Rust), or a signed HTTP request (any language) | The control API |

All three check the input against the job's type before anything is stored, apply
[the same-work rules](03-pipelines.md#the-same-work-is-done-once), and record who asked.

## Start options

Every way of starting takes the same options, set with the same methods before the start is
awaited or sent:

| Method | Effect |
| --- | --- |
| `.priority(n)` | The run's priority in its queue (an `i16`), in place of the job's. |
| `.not_before(at)` | The run waits in the queue until this time. |
| `.dry_run()` | A dry run; only a job with `supports_dry_run` accepts one. |
| `.without_children()` | Nothing linked starts when the run ends. |
| `.even_if_queued()` | Create a run even when the same work is already queued. |
| `.ignore_conditions()` | Run even when `only_if`, needs, `if_changed` or `latest_date_only` would skip it. |
| `.for_date(date)` | For a [dated job](02-jobs.md#dated-jobs), the date the run is for, in place of the latest valid date (or, from `run.start`, the calling run's date). For an undated job the control API refuses it (400); `run.start` and `InAppClient` ignore it. |
| `.timeout(duration)`, `.no_timeout()` | A timeout for this run only, in whole seconds, or none. |

Any of them except `.priority(n)` and `.for_date(date)` makes the request deliberate, so it never
joins queued work. A date is part of what the same work is, so a start joins only a queued run
for the same date.
Through the control API, `.ignore_conditions()` and a timeout need the `administer` scope; code
in your binary and job functions are trusted and need none. Every start answers a `Started`:
`New(run_id)`, `Joined(run_id)` when the same work was already queued, or `Repeated(run_id)` when
the request was made before.

## Serving the API

A scheduler serves the API when started with `--listen <address>` and `--callers <file>`. The
callers file names the scheduler's **audience** (the name tokens must be addressed to) and each
trusted caller with its public keys and limits. See the
[configuration reference](../reference/configuration.md#the-callers-file).

```toml
audience = "market-production"

[[caller]]
name = "billing-service"
keys = ["<base64url public key>"]   # Ed25519; list several while rotating
max_scope = "operate"
```

Keep the API on a private network and encrypt the connection, with a proxy or a load balancer
that terminates TLS. The signed tokens answer "who is this and what may they do"; the network
answers "who can even try".

## Scopes

| Scope | Covers |
| --- | --- |
| `read` | Every GET |
| `operate` | Start, cancel, retry, check now, cancel a chain |
| `administer` | Pauses, dated overrides, backfills, mark as succeeded, and a start with `ignore_conditions` or `timeout_seconds` |

Each scope includes the ones before it. A token can ask for no more than its caller's
`max_scope`. Scope is the only check: one team runs a scheduler, so every token covers every job.
Any token with `read` sees everything, and an action needs only its scope, also when it reaches
several jobs, such as pausing a queue or cancelling a chain.

## Signed requests from any language

Every request to `/v1/…` carries `Authorization: Bearer <token>`. The token is a compact JWS
(RFC 7515) holding a JWT (RFC 7519), signed with Ed25519, and good for one request only.

**Header** (base64url without padding):

```json
{ "alg": "Ed25519", "typ": "downbeat-request+jwt", "kid": "Q2hhbmdlTWVQ" }
```

- `alg` is `Ed25519` (RFC 9864). `EdDSA` is accepted too.
- `typ` must be exactly `downbeat-request+jwt`.
- `kid` is the first 12 characters of the base64url public key. It must be present.

**Payload**, for `POST /v1/jobs/daily_report/runs` with body `{"for_date":"2026-11-20"}`:

```json
{
  "iss": "billing-service",
  "sub": "billing-service",
  "aud": "market-production",
  "iat": 1795132800,
  "exp": 1795132860,
  "jti": "kL0x9c2Vq3tYbW1pZ3rS8A",
  "scope": "operate",
  "htm": "POST",
  "htu": "/v1/jobs/daily_report/runs",
  "body_sha256": "<base64url SHA-256 of the exact body bytes>"
}
```

| Claim | Rule |
| --- | --- |
| `iss` | The caller's `name` in the callers file. |
| `sub` | The actor. It must equal `iss` unless the caller has `acts_for_people = true`. |
| `aud` | The scheduler's `audience`. |
| `iat`, `exp` | Seconds since the epoch. `exp - iat` is at most 60. Clocks may differ by 5 seconds. |
| `jti` | A random id. A token for a request that is not a GET is accepted once. |
| `scope` | `read`, `operate` or `administer`. |
| `htm` | The request's method. |
| `htu` | The request's path and query exactly as sent, such as `/v1/runs?status=failed`. Not the host. |
| `body_sha256` | The SHA-256 of the exact body bytes, base64url without padding. Leave it out when the body is empty. |

The **signature** is Ed25519 over the ASCII bytes of `<header>.<payload>`, appended as a third
base64url part. Any JWT library that supports Ed25519 can make one: set the header fields above
and sign the claims. Sign a fresh token for every request.

The scheduler checks, in order: the form, `typ` and `alg`; the signature against the issuing
caller's keys; `aud`; the lifetime; that `htm`, `htu` and the body hash match the request; that
the actor and scope are within the caller's limits; the caller's rate limit; and, for a
request that is not a GET, that `jti` has not been used. Then the endpoint checks the scope it
needs. A missing, invalid, expired or reused token is answered 401; a valid token that does not
cover the request, 403.

Health checks (`/healthz`, `/readyz`) and `/version` need no token.

### Making a key pair

```sh
downbeat-console keygen billing-service.pem
```

It writes the private key as PKCS#8 PEM and prints the public key for the callers file.
`openssl genpkey -algorithm ed25519` writes the same private-key format; the public key the
callers file wants is the raw 32 bytes in base64url.

## `downbeat-client`

`downbeat-client` is a small crate for Rust programs outside your binary. It does the signing,
uses HTTPS only (plain HTTP is allowed only for a scheduler on `localhost` or `127.0.0.1`), and
checks the API version when it connects. It does not depend on the engine.

```rust
let scheduler = downbeat_client::Client::builder("https://scheduler.internal:7400")
    .caller("billing-service")
    .audience("market-production")
    .key_from_env("DOWNBEAT_KEY")?          // or .key_from_file(path)?, or .key(PrivateKey)
    .connect()
    .await?;

let started = scheduler
    .start("daily_report", &())
    .for_date(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap())
    .priority(10)
    .idempotency_key("report-2026-11-20")
    .send()
    .await?;
println!("{started:?}"); // Started::New(…), Joined(…) or Repeated(…)
```

- **Typed starts.** A product declares the jobs its services may start, with their input types, in
  a small crate those services share. `start_job` then checks the input type at compile time:

  ```rust
  // In the shared crate. Its types derive `Serialize`; the product also derives `JobData` on them,
  // for example behind a cargo feature only the product enables.
  downbeat_client::job_name!(pub send_report: ReportRequest);

  // In a service.
  scheduler.start_job(send_report, &ReportRequest { user_id: 42 }).send().await?;
  ```

  In the product, mark the job with the declaration it serves, so the declaration cannot drift
  from it: renaming the job or changing its input then fails to compile until the shared crate
  follows.

  ```rust
  #[job(serves = shared::send_report)]
  async fn send_report(run: Run, request: ReportRequest) -> JobResult<()> { … }
  ```

  `start(name, &input)` does the same by name, for when there is no shared crate. Either way the
  scheduler checks the input against the job's real type and answers 422 when it does not fit.
- **Retries are safe.** `send` gives every start an idempotency key (yours, or a generated one)
  and retries with the same key after a connection error, a timeout, a 429, 502, 503 or 504, up to
  four tries. A refused request (401, 403, 422) or a 500 is not retried.
- **Keys rotate by overlap.** List the new public key beside the old one in the callers file,
  switch the client to the new private key, then remove the old public key.
- **Other builder options**: `.scope(Scope::Administer)` (default `operate`),
  `.certificate_authority(pem)?` to trust your own CA, `.timeout(duration)` (default 30 seconds),
  and `.local()` for a scheduler started with `--local`.
- **One method per endpoint**, in the order of the [HTTP API reference](../reference/http-api.md):

  | For | Methods |
  | --- | --- |
  | Jobs | `jobs()`, `job(name)`, `start(name, &input)`, `start_job(handle, &input)` |
  | Pipelines and chains | `pipelines()`, `pipeline(name)`, `chain(id)`, `cancel_chain(id)` |
  | Runs | `runs(&RunsQuery::new().status(RunStatus::Failed).job("x"))`, `run(id)`, `cancel_run(id)`, `retry(id)`, `mark_succeeded(id, &request)`, `check_now(id)` |
  | Schedules and queues | `calendar(date)`, `schedules()`, `start_schedule(name)`, `queues()` |
  | Pauses | `pauses(&page)`, `pause(&PauseTarget::Job("x".into()), &request)`, `resume(&PauseTarget::All)`; a `PauseTarget` is `Schedule`, `Job` or `Queue` with a name, or `All` |
  | Overrides and backfills | `overrides(date, &page)`, `add_override(&request)`, `remove_override(id)`, `backfills(job, &page)`, `start_backfill(&request)`, `cancel_backfill(id)` |
  | History | `audit(&page)`, `report(days)` |

  Every method that changes something returns a builder: `.send().await` makes the change and
  `.preview().await` answers what it would do, changing nothing, as in
  `scheduler.pause(&PauseTarget::All, &request).preview().await?`. A start is a `Start` with its
  own options; the other changes are an `Action`. `start_schedule(name)` starts the schedule's job now with
  the input the schedule gives a run now, and takes the same options. To start a new chain from a finished run, start its job
  with the run's `input` and `.even_if_queued()`, as the console's Restart button does. `RunsQuery` has a setter for each filter `GET /v1/runs`
  takes, plus `limit` and `cursor`. `audit`, `backfills`, `overrides` and `pauses` return one `Page`
  and take a `PageRequest`: `PageRequest::new()` for the first page, and `.cursor(next)`, with
  the `next_cursor` of the page before, for the next; `overrides` and `backfills` also take an
  optional date or job to keep. A method that creates something answers what it created: `retry`
  the new run's id, `start_backfill` the backfill's id, and `add_override` each
  saved override's id. The other actions answer `Done`, whose `message` says what happened.
- **Requests and answers can grow.** Build a request with `new(…)` from its required fields and a
  setter for each optional one, such as `PauseRequest::new("bad upstream data").until(end)` or
  `BackfillRequest::new("summarise_day", from, to).continue_on_failure()`. Every request, answer
  and error type is `#[non_exhaustive]`, so a match needs a `_` arm and a later version can add a
  field or a variant without breaking your code.
- **Statuses and codes are enums.** A run's `status` is a `RunStatus`, its reason codes are
  `QueuedBecause`, `SkippedBecause` and `FailedBecause`, and an error's `code` is an `ErrorCode`.
  Each has an `Unknown` variant: a word a newer scheduler sends that this client does not know
  reads as `Unknown` instead of failing the whole answer.
- **Acting for someone else**: `client.acting_for("asha@example.com", Scope::Operate)` returns
  another `Client`, sharing the connection, that signs as that actor with that scope. Only a caller with `acts_for_people = true` may do this.
- **Errors**: `Error::Api { status, code, message }` carries the scheduler's answer, with `code`
  an `ErrorCode` such as `ErrorCode::Forbidden`.
  `Error::Connection` means the scheduler could not be reached or its answer could not be read;
  the HTTP library's own error is the `source()` of its `ConnectionError`.
  `Error::is_transient()` says whether retrying could help. A 401 for an expired token adds
  "check this machine's clock".

## From a shell

`downbeat call` signs one request with a caller's key and prints the answer, so you need no
token code to try an endpoint. Install it with
`cargo install --path crates/downbeat-client --features cli`. Against a scheduler started with
`--local`:

```sh
downbeat call --local GET /v1/jobs
```

Against production, name the caller, the audience and the key; `--body -` reads standard input:

```sh
echo '{"input":{"user_id":42}}' | downbeat call --scheduler https://jobs.internal:7400 \
  --caller billing-service --audience production --key billing.pem \
  --body - POST /v1/jobs/send_report/runs
```

The token's scope is `read` for a GET and `operate` otherwise; `--scope` changes it. A refused
request prints `error: <status> <code>: <message>` and exits 1.

`downbeat start` starts a job, with a safe retry, and prints its run. `--wait` waits for the
whole chain and prints each job's status and reason, so a script or a deploy step can check a run
in staging:

```sh
downbeat start --local --input '{"user_id":42}' --wait --wait-timeout 10m send_report
```

It exits 0 when no job in the chain failed, expired or was cancelled, 1 otherwise, and 3 when the
timeout passes first. See the
[command line reference](../reference/cli.md#downbeat-from-downbeat-client) for every flag.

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

A start with an idempotency key (the `Idempotency-Key` header, or `.idempotency_key(…)`) stores
the key beside the run it produced, in the same transaction. Repeating the request returns that
run with `repeated: true` (in Rust, `Started::Repeated`) and creates nothing, even if the run has
finished since.

- Keys are separate per caller and actor, and per job. Through the API the key's owner is
  `<caller>/<actor>`; through `InAppClient` it is the actor.
- Keys are kept for seven days.
- Two retries in flight at once are safe: the second waits for the first to commit, then gets its
  run.
- There is no transaction with your own database. A caller that must not lose a job writes its
  own record first, then starts the job with a key derived from that record, retrying until it
  gets an answer.

Without a key, [rule 1](03-pipelines.md#the-same-work-is-done-once) still joins a request to a
queued run for the same work, and the answer says `joined: true` (HTTP 200 rather than 201).

## Previews

Every action accepts `?preview=true`. It changes nothing and returns
`Preview { effects, false_conditions }`: one sentence per effect, and for a start that ignores
conditions, the conditions that are false right now. A preview is still a request that is not a
GET, so it needs a fresh token and the action's scope. From Rust, call `.preview()` instead of `.send()` on the
method's builder.
