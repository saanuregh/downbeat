//! Processes: the child process each function run gets, the programs a task runs as its steps,
//! guarded product code, timeouts, shutdown, and a database host that vanishes.

mod child_processes;
mod guarded_code;
mod lost_database;
mod program_steps;
mod programs;
mod shutdown;
mod state;
mod timeouts;
