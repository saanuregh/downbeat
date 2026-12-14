use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, TaskData)]
struct OnTupleField(#[task_data(not_compared)] u32);

fn main() {}
