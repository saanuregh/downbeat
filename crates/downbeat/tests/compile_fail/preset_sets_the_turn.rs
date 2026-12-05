use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, JobData)]
struct Order {
    account: u32,
}

const PER_ACCOUNT: downbeat::Policy =
    downbeat::Policy { turn: downbeat::Turn::OnePer("account"), ..downbeat::Policy::DEFAULT };

#[job(preset = PER_ACCOUNT)]
async fn place_order(_run: Run, order: Order) -> JobResult<()> {
    let _ = order;
    Ok(())
}

fn main() {}
