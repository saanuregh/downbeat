use downbeat::InAppClient;
use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[task]
async fn writes_for_real(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn starts_it(run: Run) -> TaskResult<()> {
    run.start(writes_for_real, ()).dry_run().await?;
    Ok(())
}

async fn from_the_app(client: &InAppClient) {
    let _ = client.start(writes_for_real, ()).dry_run().await;
}

fn in_a_test() {
    let _ = TestRun::new(writes_for_real).dry_run();
}

fn main() {
    let _ = (from_the_app, in_a_test);
}
