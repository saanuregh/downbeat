//! A run's life in the worker: claiming, preparing, leases, retries, waiting, how it ends, and
//! recovery when a worker dies or stops.

mod claims;
mod connections;
mod decision_writes;
mod decoding;
mod endings;
mod grace;
mod leases;
mod preparing;
mod recovery;
mod retries;
mod stopping;
mod waiting;
mod warnings;
