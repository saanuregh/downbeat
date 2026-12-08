use downbeat::prelude::*;

#[program]
fn export(account: u32, dry_run: &DryRun) -> Program {
    let _ = dry_run;
    Program::new("export").arg(account)
}

fn main() {}
