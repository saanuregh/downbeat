use downbeat::prelude::*;

#[task(supports_dry_run)]
async fn settle(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
