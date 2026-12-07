use downbeat::prelude::*;

struct Pool;

#[task]
async fn takes_mut(_run: Run, _pool: &mut Pool) -> TaskResult<()> {
    Ok(())
}

fn main() {}
