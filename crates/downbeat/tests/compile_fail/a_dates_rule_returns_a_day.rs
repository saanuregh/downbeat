use downbeat::prelude::*;

/// A schedule's day rule: it can move times, which a job's dates cannot.
fn weekdays(_date: NaiveDate, _nothing: &()) -> Day {
    Day::Normal
}

#[job(dates = weekdays)]
async fn summary(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
