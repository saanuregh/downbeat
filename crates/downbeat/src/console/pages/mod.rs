//! The console's screens, one file each. Each file registers its own routes in its `register`,
//! so a screen grows without touching this file or `console/mod.rs`.

mod audit;
mod backfill;
mod calendar;
mod chain;
mod overview;
mod pause;
mod pipeline;
mod pipelines;
mod queues;
mod report;
mod run;
mod runs;
mod task;
mod tasks;

use std::sync::Arc;

use axum::Router;

use super::Console;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    let router = overview::register(router);
    let router = tasks::register(router);
    let router = task::register(router);
    let router = backfill::register(router);
    let router = runs::register(router);
    let router = run::register(router);
    let router = chain::register(router);
    let router = pipelines::register(router);
    let router = pipeline::register(router);
    let router = queues::register(router);
    let router = pause::register(router);
    let router = calendar::register(router);
    let router = report::register(router);
    audit::register(router)
}

/// Whether a run's reason says more than its status badge: every reason but a plain success.
fn says_more(status: crate::rpc::types::RunStatus, reason: &str) -> bool {
    !(status == crate::rpc::types::RunStatus::Succeeded && reason == crate::reasons::succeeded())
}

/// A word of the API (`cancel_run`, `not_ready`) as people read it: "cancel run".
fn humanize(word: &str) -> String {
    word.replace('_', " ")
}
