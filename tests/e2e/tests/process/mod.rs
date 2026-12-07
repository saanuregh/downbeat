//! Processes: the child process each function run gets, program tasks and steps, guarded product
//! code, timeouts and shutdown.

mod child_processes;
mod guarded_code;
mod program_steps;
mod programs;
mod shutdown;
mod state;
mod timeouts;

use std::time::Duration;

use crate::support::SOON;

/// Waits for a file holding a process id, and returns the id.
pub(super) async fn pid_in(file: &std::path::Path) -> u32 {
    let deadline = tokio::time::Instant::now() + SOON;
    loop {
        if let Some(pid) = std::fs::read_to_string(file).ok().and_then(|text| text.trim().parse().ok()) {
            return pid;
        }
        assert!(tokio::time::Instant::now() < deadline, "{} was not written", file.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
