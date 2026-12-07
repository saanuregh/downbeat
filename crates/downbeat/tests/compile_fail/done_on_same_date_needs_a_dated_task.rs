use downbeat::prelude::*;

#[task]
async fn undated_prices(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn dated_report(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("reports", |pipeline| {
        pipeline.task(undated_prices);
        pipeline.task(dated_report).needs(undated_prices.done_on_same_date());
    });
    definition
}

fn main() {
    let _ = definition;
}
