use downbeat::prelude::*;

mod shared {
    downbeat::declare_job!(pub send_report: u32);
}

#[job(serves = shared::send_report)]
async fn make_report(_run: Run, user: u32) -> JobResult<()> {
    let _ = user;
    Ok(())
}

fn main() {}
