use downbeat::prelude::*;

#[task]
async fn two_inputs(_run: Run, a: u32, b: u32) -> TaskResult<u32> {
    Ok(a + b)
}

fn main() {}
