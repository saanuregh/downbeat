use downbeat::prelude::*;

struct AppState;
struct Other;

#[task]
async fn reads_other(_run: Run, _other: &Other) -> TaskResult<()> {
    Ok(())
}

fn definition() -> Definition<AppState> {
    let mut definition =
        Definition::new(chrono_tz::UTC, || async { Ok::<_, std::convert::Infallible>(AppState) });
    definition.pipeline("reports", |pipeline| {
        pipeline.task(reads_other);
    });
    definition
}

fn main() {
    let _ = definition;
}
