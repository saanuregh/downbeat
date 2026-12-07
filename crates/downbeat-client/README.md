# downbeat-client

The client of a [downbeat](https://github.com/downbeat-rs/downbeat) server's API: start tasks and read runs, pipelines and schedules from a Rust service, without depending on the engine.

```rust
use downbeat_client::{Client, declare_task};

declare_task!(pub send_report: String);

async fn start(client: &Client) -> Result<(), downbeat_client::Error> {
    client.start(send_report, &"2026-12-05".to_owned()).priority(5).await?;
    Ok(())
}
```

The `downbeat` crate re-exports it at `downbeat::rpc`. See [the Rust client](https://github.com/downbeat-rs/downbeat/blob/main/docs/integrate/rust-client.md) for a guide and the [API reference](https://github.com/downbeat-rs/downbeat/blob/main/docs/reference/api.md) for every method.

Licensed under the MIT license.
