use downbeat::prelude::*;

#[job(latest_date_only)]
async fn undated(_run: Run, input: u32) -> JobResult<u32> {
    Ok(input)
}

fn main() {}
