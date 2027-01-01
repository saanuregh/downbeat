# API and clients

Services can start tasks and inspect runs over HTTP JSON-RPC (`POST /rpc`), through the
`downbeat-client` crate, or directly from inside the product binary with `InAppClient`.

The source of truth for every RPC method, request/response struct, and error code is
[`crates/downbeat-client/src/`](../crates/downbeat-client/src) and
[`crates/downbeat/src/rpc/`](../crates/downbeat/src/rpc).

## HTTP JSON-RPC

The server serves JSON-RPC 2.0 at `POST /rpc` on `DOWNBEAT_LISTEN` with
`Authorization: Bearer <key>`.

Generate a key per calling service:

```sh
<binary> keygen --name billing-service
```

Add the printed `name=<sha256>` entry to the server's `DOWNBEAT_API_KEYS` and give the raw key to
the caller. By default every key in `DOWNBEAT_API_KEYS` has full access (every action is audited
under the key's name). To restrict keys, assign `key:<name>` entries in `DOWNBEAT_ROLE_VIEWER` and
`DOWNBEAT_ROLE_OPERATOR` (once either role variable is set, every key in `DOWNBEAT_API_KEYS` must
be assigned a role; unmapped keys are refused at startup), enable `DOWNBEAT_DATABASE_ROLES=true`
and manage live grants with `<binary> access grant --key <name> --role viewer|operator`, or
register a custom [`Definition::access_for`](access-control.md) hook. Rotate a key by adding the
new entry, switching callers, then removing the old entry.

Example (`tasks.start`):

```sh
curl -sS https://downbeat.internal/rpc \
  -H "Authorization: Bearer $SCHEDULER_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tasks.start","params":{"name":"daily_report","request":{"for_date":"2026-11-20"},"idempotency_key":"report-2026-11-20"}}'
```

- **Idempotency**: pass `idempotency_key` on any start you may retry, and make the key unique to that
  request. The same request with the key returns the original run (`repeated`) for 7 days. The same key
  with another input, `for_date` or option is refused with `conflict`.
  A key is at most 255 bytes.
- **Previews**: mutating methods that depend on current state accept `"preview": true` and return
  what would happen without making changes.
- **Pagination**: list methods return `next_cursor`; pass it as `cursor` for the next page.
- **Errors**: match on `error.data.code` (such as `forbidden`, `not_found`, `conflict`,
  `bad_input`, `database`), not the message string. Authorization refusals return HTTP `200` with
  JSON-RPC code `-32000` and `error.data.code = "forbidden"`. A write-only key (no view access)
  receives `forbidden` on every read method and on unknown targets, so callers cannot probe whether
  a task or run exists. `downbeat_client::types::ErrorCode` is `#[non_exhaustive]`, so include a
  `_ =>` wildcard arm when matching on it; future error codes are non-breaking additions.

Operators can also start a task from the CLI with `<binary> start`, or backfill one with
`<binary> backfill`, using `DOWNBEAT_SERVER_URL` and `DOWNBEAT_API_KEY`.

## Rust client (`downbeat-client`)

External Rust services depend on `downbeat-client` alone (no engine or Postgres dependencies).
`downbeat` also re-exports it as `downbeat::rpc`.

```rust
use downbeat_client::Client;
use downbeat_client::methods::TasksStart;
use downbeat_client::types::StartRequest;

let client = Client::new("https://downbeat.internal", std::env::var("SCHEDULER_API_KEY")?);
let started = client
    .call(TasksStart {
        name: "daily_report".into(),
        request: StartRequest::default().for_date(date).priority(10),
        idempotency_key: Some(format!("report-{date}")),
    })
    .await?;
println!("{}", started.run_id());
```

Each RPC method is a struct in `downbeat_client::methods`, and `client.call(method)` answers that
method's own type (`TasksStart` answers `Started`). `client.preview(method)` asks what a call would do,
and compiles only for a method that has a preview. When the method is chosen at run time, send a
`downbeat_client::Request` instead: `client.call(request)` answers its JSON.

For compile-time checked task inputs across services, declare tasks in a shared crate that depends
only on `downbeat-client` and `serde`, with `downbeat_client::declare_task!(pub send_report: ReportRequest)`,
and call `client.start(send_report, &input)`. In the product binary, either enable an optional
feature in the shared crate (`#[cfg_attr(feature = "engine", derive(downbeat::TaskData))]`) or wrap
the shared input type in `downbeat::Json<ReportRequest>`:

```rust
mod shared {
    use serde::{Deserialize, Serialize};
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReportRequest {
        pub user_id: u64,
    }
    downbeat_client::declare_task!(pub send_report: ReportRequest);
}

async fn request_report(
    client: &Client,
    user_id: u64,
    date: downbeat_client::jiff::civil::Date,
) -> Result<Started, downbeat_client::Error> {
    client
        .start(shared::send_report, &shared::ReportRequest { user_id })
        .priority(10)
        .idempotency_key(format!("report-{user_id}-{date}"))
        .await
}
```

`Client` enforces HTTPS except for loopback addresses, times out after 30 seconds, and does not
auto-retry.

## `InAppClient`

Code running inside the product binary (outside a task, such as an HTTP handler) can start tasks
directly against Postgres using the task handle and no API key:

```rust
let tasks = downbeat::InAppClient::connect(definition, &database_url).await?;
let started = tasks
    .start(daily_report, ())
    .for_date(date)
    .actor("admin-ui:asha")
    .idempotency_key(format!("report-{date}"))
    .await?;
println!("{}", started.run_id());
```

`InAppClient` applies the same validation, deduplication, and audit rules as `tasks.start`.

A task never starts another task: what follows it is linked in its pipeline (`.after(…)`), where
`check` and the console see it. So `InAppClient::connect` refuses inside a task's process, and an
`on_event` callback should report, not start tasks.

`InAppClient::connect` and `downbeat::migrate` take the database's URL or a `downbeat::Postgres`,
which keeps the password apart from the URL. They follow the rules for `DOWNBEAT_DATABASE_URL` and
`DOWNBEAT_DATABASE_PASSWORD` in [Running and deploying](running.md#core-environment-variables)
but read neither variable:

```rust
let database = downbeat::Postgres::url(&database_url).password(std::env::var("APP_DATABASE_PASSWORD")?);
let tasks = downbeat::InAppClient::connect(definition, database).await?;
```
