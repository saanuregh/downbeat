use downbeat::prelude::*;

fn always() -> bool {
    true
}

#[task(accepts = always)]
async fn tidy_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
