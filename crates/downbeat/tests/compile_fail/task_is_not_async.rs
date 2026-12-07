use downbeat::prelude::*;

#[task]
fn not_async(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
