use downbeat::prelude::*;

mod shared {
    downbeat_api::job_name!(pub send_report: u32);
}

#[job(serves = shared::send_report)]
async fn make_report(_run: Run, user: u32) -> JobResult<()> {
    let _ = user;
    Ok(())
}

fn main() {}
