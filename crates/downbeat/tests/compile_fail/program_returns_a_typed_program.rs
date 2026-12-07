use downbeat::prelude::*;

#[program]
fn counts_rows() -> Program<u64> {
    Program::new("wc")
}

fn main() {}
