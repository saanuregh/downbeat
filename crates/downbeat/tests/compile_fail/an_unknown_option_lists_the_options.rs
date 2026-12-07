use downbeat::prelude::*;

#[task(fresh_process)]
async fn crunch(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
