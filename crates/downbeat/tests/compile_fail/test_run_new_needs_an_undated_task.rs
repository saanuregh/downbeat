use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[task]
async fn daily_report(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

async fn a_test() {
    let run = TestRun::new(daily_report);
    let _ = daily_report.test(&run).await;
}

fn main() {
    let _ = a_test;
}
