use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, JobData)]
struct Order {
    account: u32,
}

const ALONE: downbeat::Policy = downbeat::Policy { turn: downbeat::Turn::OneAtATime, ..downbeat::Policy::DEFAULT };

#[job(preset = ALONE, one_per = account)]
async fn place_order(_run: Run, order: Order) -> JobResult<()> {
    let _ = order;
    Ok(())
}

fn main() {}
