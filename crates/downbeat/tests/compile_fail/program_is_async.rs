use downbeat::prelude::*;

#[program]
async fn lists_files() -> Program<()> {
    Program::new("/bin/ls")
}

fn main() {}
