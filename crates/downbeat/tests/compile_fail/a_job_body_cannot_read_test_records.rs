use downbeat::prelude::*;

#[job]
async fn fetch(run: Run) -> JobResult<()> {
    let _ = run.started_all();
    Ok(())
}

fn main() {}
