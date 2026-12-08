use downbeat::prelude::*;

#[task(timeout = 10.minutes())]
async fn sends_report(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
