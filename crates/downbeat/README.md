# downbeat

The engine of [downbeat](https://github.com/downbeat-rs/downbeat): tasks written as typed async Rust functions, pipelines that chain them, schedules, and the server and worker roles that run them, with Postgres as the only dependency.

```rust
use downbeat::prelude::*;

#[task(attempts = 3, timeout = 10.minutes())]
async fn send_report(run: Run, day: NaiveDate) -> TaskResult<()> {
    run.progress("rendering");
    Ok(())
}
```

Start with the [quick start](https://github.com/downbeat-rs/downbeat/blob/main/docs/build/quick-start.md); the [docs map](https://github.com/downbeat-rs/downbeat/blob/main/docs/README.md) lists every page.

Licensed under the MIT license.
