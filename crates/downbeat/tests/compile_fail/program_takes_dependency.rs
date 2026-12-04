use downbeat::prelude::*;

struct Pool;

#[program]
fn lists_files(_pool: &Pool) -> Program<()> {
    Program::new("/bin/ls")
}

fn main() {}
