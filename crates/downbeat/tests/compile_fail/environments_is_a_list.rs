use downbeat::prelude::*;

#[job(environments = "production")]
async fn backs_up(_run: Run) -> JobResult<()> {
    Ok(())
}

fn main() {}
