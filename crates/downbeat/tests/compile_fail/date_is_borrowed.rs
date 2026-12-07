use downbeat::prelude::*;

#[task]
async fn borrows_its_date(_run: Run, date: &ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn main() {}
