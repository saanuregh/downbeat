use downbeat::prelude::*;

#[job]
async fn tick(_run: Run) -> JobResult<()> {
    Ok(())
}

fn clock(pipeline: &mut Pipeline) {
    // `.shifted` moves the times of `daily_at`; `every` counts from midnight or its window.
    pipeline.job(tick).schedule(every(5.minutes()).shifted(1.minutes()));
}

fn main() {
    let _ = clock;
}
