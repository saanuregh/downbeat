use downbeat::prelude::*;

#[program]
fn export(day: u32) -> Program {
    Program::new("./export").arg(day)
}

fn main() {
    let Outcome::Succeeded(spec) = export.test(&downbeat::testing::TestRun::new(export), 7) else { return };
    let _ = spec.program;
}
