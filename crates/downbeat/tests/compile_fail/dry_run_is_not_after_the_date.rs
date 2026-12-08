use downbeat::prelude::*;

#[task]
async fn settle(_run: Run, date: ForDate, account: u32, dry_run: DryRun) -> TaskResult<u32> {
    let _ = (date, dry_run);
    Ok(account)
}

fn main() {}
