use downbeat::prelude::*;

struct Pool;

#[task]
async fn input_last(_run: Run, _pool: &Pool, n: u32) -> TaskResult<u32> {
    Ok(n)
}

fn main() {}
