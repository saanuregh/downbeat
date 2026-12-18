use downbeat::prelude::*;

struct Report {
    rows: u32,
}

#[task]
async fn writes_report(_run: Run) -> TaskResult<Report> {
    Ok(Report { rows: 1 })
}

fn main() {}
