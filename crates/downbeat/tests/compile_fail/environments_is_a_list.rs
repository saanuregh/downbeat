use downbeat::prelude::*;

#[task(environments = "production")]
async fn backs_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
