use downbeat::prelude::*;

/// Says whether a date is open but not why it is off, which a job's dates rule must.
fn weekdays(_date: NaiveDate, _nothing: &()) -> bool {
    true
}

#[job(dates = weekdays)]
async fn summary(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
