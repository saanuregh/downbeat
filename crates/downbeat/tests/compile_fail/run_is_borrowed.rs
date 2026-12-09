use downbeat::prelude::*;

#[task]
async fn report(run: &Run) -> TaskResult<()> {
    let _ = run;
    Ok(())
}

fn main() {}
