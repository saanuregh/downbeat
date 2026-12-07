use downbeat::prelude::*;

#[task(latest_date_only)]
async fn undated(_run: Run, input: u32) -> TaskResult<u32> {
    Ok(input)
}

fn main() {}
