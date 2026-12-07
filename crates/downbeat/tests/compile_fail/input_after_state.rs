use downbeat::prelude::*;

struct AppState;

#[task]
async fn input_last(_run: Run, _state: &AppState, n: u32) -> TaskResult<u32> {
    Ok(n)
}

fn main() {}
