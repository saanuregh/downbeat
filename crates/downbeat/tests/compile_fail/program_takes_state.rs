use downbeat::prelude::*;

struct AppState;

#[program]
fn lists_files(_state: &AppState) -> Program {
    Program::new("/bin/ls")
}

fn main() {}
