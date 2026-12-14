use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, TaskData)]
#[task_data(not_compared)]
struct OnContainer {
    value: u32,
}

fn main() {}
