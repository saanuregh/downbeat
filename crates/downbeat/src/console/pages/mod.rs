//! The console's screens, one file each. Each file registers its own pages, the screen and its
//! actions, in its `register`, so a screen grows without touching this file or `console/mod.rs`.
//!
//! A page is `#[page("/(console)/…", with(Section::…))]`: the `(console)` group puts it inside the
//! sign-in layer and the frame without showing in its address, and the section marks the top bar
//! and names the title. It reads through [`operations`](crate::console::operations), and acts as
//! [`session::current`](crate::console::session::current)`(cx).actor()`.

mod audit;
mod calendar;
mod chain;
mod overview;
mod pipeline;
mod pipelines;
mod queues;
mod report;
mod run;
mod runs;
mod task;
mod tasks;

use topcoat::router::RouterBuilder;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    let router = overview::register(router);
    let router = tasks::register(router);
    let router = task::register(router);
    let router = runs::register(router);
    let router = run::register(router);
    let router = chain::register(router);
    let router = pipelines::register(router);
    let router = pipeline::register(router);
    let router = queues::register(router);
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
