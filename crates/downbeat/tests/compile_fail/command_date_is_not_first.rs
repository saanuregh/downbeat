use downbeat::prelude::*;

#[command]
fn exports(input: u32, date: ForDate) -> Program<()> {
    Program::new("/bin/export").arg(input).arg(date)
}

fn main() {}
