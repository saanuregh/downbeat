use downbeat::prelude::*;

#[job(preset = heavy)]
async fn nightly(_run: Run) -> JobResult<()> {
    Ok(())
}

fn main() {}
