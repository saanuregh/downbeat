use downbeat::InAppClient;
use downbeat::prelude::*;

#[task]
async fn undated_target(_run: Run) -> TaskResult<()> {
    Ok(())
}

async fn from_the_app(client: &InAppClient, day: NaiveDate) {
    let _ = client.start(undated_target, ()).for_date(day).await;
}

fn main() {
    let _ = from_the_app;
}
