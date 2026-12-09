use downbeat::prelude::*;

#[program]
fn export(run: Run) -> Program {
    let _ = run;
    Program::new("./export")
}

fn main() {}
