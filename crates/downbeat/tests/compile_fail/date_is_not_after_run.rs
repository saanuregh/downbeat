use downbeat::prelude::*;

#[task]
async fn dated_late(_run: Run, input: u32, date: ForDate) -> TaskResult<u32> {
    let _ = date;
    Ok(input)
}

fn main() {}
