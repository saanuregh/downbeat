use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Common {
    account: u32,
}

#[derive(Serialize, Deserialize, TaskData)]
struct Order {
    #[serde(flatten)]
    common: Common,
    quantity: u32,
}

fn main() {}
