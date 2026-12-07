use downbeat::prelude::*;

#[task]
async fn generic<T>(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn main() {}
