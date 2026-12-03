use downbeat::prelude::*;

#[command]
fn export(day: u32) -> Program<()> {
    Program::new("./export").arg(day)
}

fn main() {
    let spec = export.test(&downbeat::testing::TestRun::new(), 7);
    let _ = spec.program;
}
