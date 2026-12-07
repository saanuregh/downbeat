use downbeat::prelude::*;

#[task]
async fn takes_input_first(input: u32, _run: Run) -> TaskResult<u32> {
    Ok(input)
}

fn main() {}
