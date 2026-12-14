use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, TaskData)]
enum OnEnumVariant {
    #[task_data(not_compared)]
    First,
}

fn main() {}
