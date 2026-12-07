use downbeat::prelude::*;
use downbeat::testing::TestRun;

struct AppState {
    lines: u32,
}

#[task]
async fn counts_lines(_run: Run, state: &AppState) -> TaskResult<u32> {
    Ok(state.lines)
}

async fn a_test() {
    let run = TestRun::new(counts_lines);
    let _ = counts_lines.test(&run).await;
}

fn main() {
    let _ = a_test;
}
