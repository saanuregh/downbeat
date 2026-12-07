use downbeat::prelude::*;

#[task(attempts = 3, backoff = 2.hours()..=10.minutes())]
async fn fetch_prices(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
