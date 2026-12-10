use downbeat::prelude::*;

#[task]
async fn export(run: Run, region: String) -> TaskResult<()> {
    run.run_program(Program::new("./export").args(["--region", region.as_str()])).await
}

#[task]
async fn export_all(run: Run, regions: Vec<String>) -> TaskResult<()> {
    run.run_program(Program::new("./export").args(regions)).await
}

fn main() {}
