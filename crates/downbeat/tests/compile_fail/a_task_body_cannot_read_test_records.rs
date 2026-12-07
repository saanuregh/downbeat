use downbeat::prelude::*;

#[task]
async fn fetch(run: Run) -> TaskResult<()> {
    let _ = run.started_all();
    Ok(())
}

fn main() {}
