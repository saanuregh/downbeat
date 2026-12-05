use downbeat::prelude::*;

#[program]
fn export(region: String) -> Program<()> {
    Program::new("./export").args(["--region", region.as_str()])
}

#[program]
fn export_all(regions: Vec<String>) -> Program<()> {
    Program::new("./export").args(regions)
}

fn main() {}
