use downbeat::prelude::*;

#[task(queue = "heavy")]
async fn builds_candles(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
