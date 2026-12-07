use downbeat::prelude::*;

#[task]
async fn dated_prices(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn undated_report(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("reports", |pipeline| {
        pipeline.task(dated_prices);
        pipeline.task(undated_report).needs(dated_prices.done_on_same_date());
    });
    definition
}

fn main() {
    let _ = definition;
}
