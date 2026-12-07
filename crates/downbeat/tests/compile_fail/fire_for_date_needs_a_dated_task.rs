use downbeat::prelude::*;

#[task]
async fn undated_target(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn pipeline(pipeline: &mut Pipeline) {
    let day = downbeat::date!("2030-01-04");
    pipeline.task(undated_target).schedule(daily_at([time!("07:00")]).decide(move |_| Fire::run().for_date(day)));
}

fn main() {
    let _ = pipeline;
}
