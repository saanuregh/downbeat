use downbeat::prelude::*;

#[task]
async fn wrong_return(_run: Run) -> Option<u32> {
    Some(1)
}

fn main() {}
