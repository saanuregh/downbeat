use downbeat::prelude::*;

struct AppState;
struct Other;

#[task]
async fn reads_two(_run: Run, _state: &AppState, _other: &Other) -> TaskResult<()> {
    Ok(())
}

fn main() {}
