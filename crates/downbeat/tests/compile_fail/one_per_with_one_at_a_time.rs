use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, JobData)]
struct Order {
    account: u32,
}

#[job(one_per = account, one_at_a_time)]
async fn place_order(_run: Run, order: Order) -> JobResult<()> {
    let _ = order;
    Ok(())
}

fn main() {}
