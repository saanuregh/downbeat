use downbeat::prelude::*;

#[job]
async fn borrows_its_date(_run: Run, date: &ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
