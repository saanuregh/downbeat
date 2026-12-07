use downbeat::prelude::*;

#[task]
async fn nse_prices(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn bse_prices(_run: Run) -> TaskResult<u32> {
    Ok(2)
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
        pipeline.task(bse_prices);
        pipeline.task(rollup).after(nse_prices).after(bse_prices);
    });
    definition
}

fn main() {
    let _ = definition;
}
