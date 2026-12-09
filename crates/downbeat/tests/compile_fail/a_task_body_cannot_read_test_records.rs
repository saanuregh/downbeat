use downbeat::prelude::*;

#[task]
async fn fetch(run: Run) -> TaskResult<()> {
    let _ = run.progress_lines();
    Ok(())
}

fn main() {}
