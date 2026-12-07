use downbeat::prelude::*;

#[task]
async fn nse_prices(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn bse_report(_run: Run) -> TaskResult<String> {
    Ok(String::new())
}

#[task]
async fn rollup(_run: Run, rows: u32) -> TaskResult<()> {
    let _ = rows;
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("prices", |pipeline| {
        pipeline.task(nse_prices);
        pipeline.task(bse_report);
        pipeline.task(rollup).after(nse_prices).or_after(bse_report);
    });
    definition
}

fn main() {
    let _ = definition;
}
