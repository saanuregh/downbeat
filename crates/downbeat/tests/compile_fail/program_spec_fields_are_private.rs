use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[task]
async fn export(run: Run, day: u32) -> TaskResult<()> {
    run.run_program(Program::new("./export").arg(day)).await
}

#[tokio::main]
async fn main() {
    let run = TestRun::new(export).program_ending(Outcome::Succeeded(()));
    let _ = export.test(&run, 7).await;
    let _ = run.programs()[0].program;
}
