use downbeat::prelude::*;

#[program]
fn exports(input: u32, date: ForDate) -> Program<()> {
    Program::new("/bin/export").arg(input).arg(date)
}

fn main() {}
