use downbeat::prelude::*;

#[job]
async fn dated_late(_run: Run, input: u32, date: ForDate) -> JobResult<u32> {
    let _ = date;
    Ok(input)
}

fn main() {}
