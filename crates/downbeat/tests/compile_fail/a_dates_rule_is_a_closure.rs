use downbeat::prelude::*;

#[task(dates = |_: NaiveDate| DateIs::open())]
async fn summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
