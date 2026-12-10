use downbeat::prelude::*;

#[task]
async fn undated_target(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn pipeline(pipeline: &mut Pipeline) {
    pipeline.task(undated_target).schedule(daily_at(time!("07:00")).for_previous_date());
}

fn main() {
    let _ = pipeline;
}
