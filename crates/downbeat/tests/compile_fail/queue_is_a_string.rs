use downbeat::prelude::*;

#[task]
async fn builds_candles(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn candles(pipeline: &mut Pipeline) {
    pipeline.task(builds_candles).queue("heavy");
}

fn main() {}
