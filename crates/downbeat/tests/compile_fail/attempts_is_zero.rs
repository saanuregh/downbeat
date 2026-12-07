use downbeat::prelude::*;

#[task(attempts = 0)]
async fn never_tried(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
