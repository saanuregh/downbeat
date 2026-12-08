use downbeat::prelude::*;

#[task]
async fn undated(_run: Run, input: u32) -> TaskResult<u32> {
    Ok(input)
}

fn numbers(pipeline: &mut Pipeline) {
    pipeline.task(undated).latest_date_only();
}

fn main() {}
