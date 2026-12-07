use downbeat::prelude::*;

#[job(fresh_process)]
async fn crunch(_run: Run) -> JobResult<()> {
    Ok(())
}

fn main() {}
