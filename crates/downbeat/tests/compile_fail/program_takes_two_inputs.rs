use downbeat::prelude::*;

#[program]
fn copies(from: String, to: String) -> Program<()> {
    Program::new("/bin/cp").arg(from).arg(to)
}

fn main() {}
