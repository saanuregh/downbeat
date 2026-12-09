use downbeat::prelude::*;

#[task]
async fn bse_report(_run: Run) -> TaskResult<String> {
    Ok(String::new())
}

#[task]
async fn rollup(_run: Run, rows: u32) -> TaskResult<()> {
    let _ = rows;
    Ok(())
}

fn has_text(report: &String) -> bool {
    !report.is_empty()
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("prices", |pipeline| {
        pipeline.task(bse_report);
        pipeline.task(rollup).after(bse_report.when(has_text));
    });
    definition
}

fn main() {
    let _ = definition;
}
