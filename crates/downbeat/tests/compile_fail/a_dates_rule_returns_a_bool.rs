use downbeat::prelude::*;

/// Says whether a date is open but not why it is off, which a task's dates rule must.
fn weekdays(_date: NaiveDate) -> bool {
    true
}

#[task(dates = weekdays)]
async fn summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
