use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[task]
async fn refresh_token(_run: Run) -> TaskResult<()> {
    Ok(())
}

async fn a_test() {
    let run = TestRun::dated(refresh_token, downbeat::date!("2030-01-07"));
    let _ = refresh_token.test(&run).await;
}

fn main() {
    let _ = a_test;
}
