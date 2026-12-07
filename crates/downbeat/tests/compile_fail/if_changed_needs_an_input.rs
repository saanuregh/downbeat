use downbeat::prelude::*;

#[task(if_changed)]
async fn takes_nothing(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

fn main() {}
