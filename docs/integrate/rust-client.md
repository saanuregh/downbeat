# The Rust client

For Rust developers who start tasks or read runs from code. It covers the `downbeat-client` crate for
services outside the product, typed task declarations shared with the product, and `InAppClient` for
code inside the product's binary. How the API behaves (keys, start options, idempotency, previews,
errors) is in [The API](api.md); every method is in the [API reference](../reference/api.md).

| Your code runs | Use | Goes through |
| --- | --- | --- |
| In a task function | [`run.start(task, input)`](../build/tasks.md#starting-other-tasks) | The worker, which writes the run |
| In the product's binary, outside a task (an admin server, say) | `InAppClient` | The engine's tables, with no key |
| In another service | `downbeat_client::Client` | The API, with a key |

All three check the input against the task's input type before anything is stored, apply
[the same-work rules](../build/pipelines.md#the-same-work-is-done-once), take the same
[start options](api.md#start-options), and record who asked.

## The `downbeat-client` crate

A service that only calls downbeat depends on `downbeat-client` alone. It does not pull in the
engine, its database driver or its macros.

```sh
cargo add downbeat-client
```

The product's own crate, `downbeat`, re-exports it as `downbeat::rpc`, so code in the product uses
the same types under that path.

Each call is one `Request` variant. `call` answers the result as JSON; `call_as` decodes it as the
type the method answers, such as `Page<RunView>` for `runs.list` or `Done` for `runs.cancel`:

```rust
use downbeat_client::types::{StartRequest, Started};
use downbeat_client::{Client, Request};

let client = Client::new("https://downbeat.internal", std::env::var("SCHEDULER_API_KEY")?);
let started: Started = client
    .call_as(Request::TasksStart {
        name: "daily_report".into(),
        request: StartRequest::default().for_date(date).priority(10),
        idempotency_key: Some(format!("report-{date}")),
        preview: false,
    })
    .await?;
println!("{}", started.run_id());
```

- **One server, one key.** `Client::new(base_url, key)` takes the server's address and this
  service's key. Keep the key in a variable whose name does not start with `DOWNBEAT_`. Cloning a
  `Client` is cheap and shares its connections.
- **HTTPS only.** The key goes in every call, so the client refuses plain HTTP except to this
  machine (`http://127.0.0.1:7400`); such a call fails as `Error::Unreachable`.
- **A 30-second limit.** A call that has not answered by then fails as `Error::Unreachable`.
- **No retries.** The client sends each call once. Give a start an `idempotency_key` and retry it
  yourself after `Unreachable`: the server answers the first start's run.
- **Previews.** A changing method's variant has `preview` when the method takes one ([which
  do](api.md#previews)); with `true`, decode the answer as `types::Preview`.
- **Requests.** Build a request type with `new(…)` and a setter for each optional field, such as
  `PauseRequest::new("bad upstream data").until(end)`.
- **Words are enums.** A run's `status` is a `RunStatus`, its reason codes are `QueuedBecause`,
  `SkippedBecause` and `FailedBecause`, and an error word is an `ErrorCode`. Each has an `Unknown`
  variant for a word a newer server sends.
- **Versions.** A new field in a request or answer type comes with a new minor version of the crate.

### Errors

| `downbeat_client::Error` | Means |
| --- | --- |
| `Refused { code, message, error_code }` | The server answered with an error: its JSON-RPC `code` as a `Code` (`Code::Application` for every application error), the sentence, and the error word as an `ErrorCode` when the operation refused. Branch on `error_code`. Printed, it shows the sentence and the word. |
| `Unreachable` | The call did not reach the server, or its answer did not arrive. The HTTP library's error is its `source()`. |
| `NotAnAnswer { status, .. }` | The answer was not an API answer to this call, such as a proxy's error page. |
| `UnexpectedResult` | The result did not decode as the type asked for. |
| `Input` | The input of a `Client::start` could not be written as JSON; nothing was sent. |

## Typed task declarations

A product can declare the tasks its services may start, with their input types, in a small crate the
product and those services share. A service then starts a task by its declaration, and the compiler
checks the input.

In the shared crate, which depends on `downbeat-client` and `serde`:

```rust
mod shared {
    use serde::{Deserialize, Serialize};
    // The product also needs `TaskData` on the input. Derive it behind a cargo feature that only the
    // product turns on, such as `#[cfg_attr(feature = "engine", derive(downbeat::TaskData))]`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, downbeat::TaskData)]
    pub struct ReportRequest {
        pub user_id: u64,
    }
    downbeat_client::declare_task!(pub send_report: ReportRequest);
}
```

`declare_task!(pub name: Input)` makes a unit type that implements `TaskDeclaration`, with the task's
name in `NAME` and its input type in `Input`.

In the product, give the task the declaration's name and take its input type:

```rust
#[task]
async fn send_report(run: Run, request: shared::ReportRequest) -> TaskResult<()> {
    run.progress(format!("rendering the report for user {}", request.user_id));
    Ok(())
}
```

Nothing ties the two at compile time. After the task is renamed, a start by the old declaration is
refused as `not_found`; after its input changes, an input that no longer decodes is refused as
`bad_input`.

In the service, `Client::start` takes the declaration and its input, offers every start option as a
setter, and adds `.idempotency_key(key)`:

```rust
async fn request_report(client: &Client, user_id: u64) -> Result<Started, downbeat_client::Error> {
    client
        .start(shared::send_report, &shared::ReportRequest { user_id })
        .priority(10)
        .idempotency_key(format!("report-{user_id}"))
        .await
}
```

`Client::start` is `tasks.start` without a preview. For a preview, send `Request::TasksStart` with
`name: send_report::NAME.into()` and `preview: true`. Either way the server checks the input against
the task's real type and refuses one that does not fit.

## `InAppClient`

Code inside the product's binary that is not a task, such as its admin web server, starts tasks
through the engine's tables, with the task's own handle and no key:

```rust
let tasks = downbeat::InAppClient::connect(definition, &database_url).await?;
let started = tasks
    .start(daily_report, ())
    .for_date(date)
    .actor("admin-ui:asha")
    .idempotency_key(format!("report-{date}"))
    .await?;
match started {
    Started::New(run_id) => println!("started {run_id}"),
    Started::Joined(run_id) => println!("already queued as {run_id}"),
    Started::Repeated(run_id) => println!("asked for before, as {run_id}"),
}
```

- `connect` builds the definition for the environment in `DOWNBEAT_ENVIRONMENT`, opens a pool of
  four connections, and migrates the schema, or with `Migrations::Manual` checks that it is up to
  date ([Upgrades](../run/upgrades.md)).
- It connects by URL, so it works whatever `sqlx` version the product uses.
- Its runs are `started_by = client`. `.actor(name)` names who asked, for the audit (default
  `app`). Idempotency keys are separate per actor and per task.
- Beside the [start options](api.md#start-options) it takes `.actor(name)` and
  `.idempotency_key(key)`. It applies every check `tasks.start` applies, so `.for_date(date)` for an
  undated task is refused.

Connecting and starting fail with `downbeat::Error`, so a caller can tell these apart:

| Variant | Means |
| --- | --- |
| `Definition` | The definition has problems; `check` lists the same ones. |
| `Database` | The database could not be reached, or a statement failed. |
| `NewerSchema` | The schema has a breaking migration newer than this build knows. |
| `OlderSchema` | The schema is behind, and the definition leaves migrating to a separate step. |
| `UnknownTask` | The task is not in the definition. |
| `NotInEnvironment` | The task [exists only in other environments](../build/tasks.md#a-task-in-some-environments-only) than `DOWNBEAT_ENVIRONMENT`; nothing was created. |
| `NoEnvironment` | The task exists only in some environments and `DOWNBEAT_ENVIRONMENT` is not set; nothing was created. |
| `NoDryRun` | A dry run of a task not marked `supports_dry_run`. |
| `Input` | The input could not be encoded, or does not fit the task. |
| `Refused` | The start was refused for another reason, such as a date for an undated task; nothing was created. |
| `Dates` | The task's `dates` or `not_before` rule failed, so the run's date could not be chosen. |

Match it with a final `_` arm, because a later version may add a variant.
