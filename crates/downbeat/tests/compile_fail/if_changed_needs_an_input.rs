use downbeat::prelude::*;

#[job(if_changed)]
async fn takes_nothing(_run: Run) -> JobResult<u32> {
    Ok(1)
}

fn main() {}
