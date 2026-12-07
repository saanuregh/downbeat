use downbeat::prelude::*;

struct AppState;

#[task]
async fn takes_mut(_run: Run, _state: &mut AppState) -> TaskResult<()> {
    Ok(())
}

fn main() {}
