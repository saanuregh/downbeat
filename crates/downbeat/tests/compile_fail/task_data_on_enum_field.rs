use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, TaskData)]
enum OnEnumField {
    First {
        #[task_data(not_compared)]
        value: u32,
    },
}

fn main() {}
