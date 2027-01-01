//! The console's screens, one file each. Each file registers its own routes in its `register`,
//! so a screen grows without touching this file or `console/mod.rs`.

mod access;
mod audit;
mod backfill;
mod calendar;
mod chain;
mod charts;
mod overview;
mod palette;
mod pause;
mod pipeline;
mod pipelines;
mod queues;
mod run;
mod runs;
mod task;
mod tasks;

use std::sync::Arc;

use axum::Router;
use maud::{Html, html};

use self::task::task_path;
use super::components::{path_segment, sentence};
use super::filters::Field;
use super::{Console, Page};
use crate::access::Action;
use crate::operations::Error;
use crate::registry::{RegisteredTask, Registry, TaskKind};
use crate::rpc::types::{RunStatus, RunView};
use crate::units::format_duration;

pub(super) fn register(router: Router<Arc<Console>>, database_roles: bool) -> Router<Arc<Console>> {
    let router = overview::register(router);
    let router = tasks::register(router);
    let router = palette::register(router);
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
    let router = if database_roles { access::register(router) } else { router };
    audit::register(router)
}

/// Whether the reader is offered to run the task, be it a start, a retry or a backfill: the definition still has it,
/// it is on, and they may.
fn may_run(page: &Page, action: Action, task: &str) -> bool {
    let registry = page.ops().registry();
    let is_on = registry.task(task).is_some_and(|found| found.off().is_none());
    is_on && page.session().permit().may_on_task(registry, action, task)
}

/// What a run's reason says beside its status, without the status it starts with: "timed out after 30m." for
/// "Failed: timed out after 30m.", and nothing for "Succeeded.".
fn beyond_status(status: RunStatus, reason: &str) -> Option<&str> {
    let word = status.as_str();
    let rest = match reason.split_at_checked(word.len()) {
        Some((start, ".")) if start.eq_ignore_ascii_case(word) => "",
        Some((start, rest)) if start.eq_ignore_ascii_case(word) => {
            rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' ')).unwrap_or(reason)
        }
        _ => reason,
    };
    (!rest.is_empty()).then_some(rest)
}

/// [`reason_beside`] without the try that failed last: "The exchange answered 503." for "Failed on attempt 3 of
/// 3: the exchange answered 503.".
fn why_ended(status: RunStatus, reason: &str) -> Option<String> {
    let rest = beyond_status(status, reason)?;
    let after_the_try = || {
        let (nth, error) = rest.strip_prefix("on attempt ")?.split_once(": ")?;
        let (nth, of) = nth.split_once(" of ")?;
        [nth, of].iter().all(|count| count.parse::<u32>().is_ok()).then_some(error)
    };
    Some(as_sentence(after_the_try().unwrap_or(rest)))
}

/// What follows the name in the engine's reasons (`reasons.rs`) that start with that of a task or a rule.
const AFTER_A_NAME: [&str; 4] =
    ["does not accept this input", "has not succeeded", "does not take `DryRun`", "is off in this deployment"];

/// [`beyond_status`] as a sentence of its own.
fn reason_beside(status: RunStatus, reason: &str) -> Option<String> {
    beyond_status(status, reason).map(as_sentence)
}

/// The rest of a reason as a sentence. One that starts with a name, a path or a code keeps it as it is written, as
/// in "nse_trading_days does not accept this input."
fn as_sentence(rest: &str) -> String {
    let (first, after) = rest.split_once(' ').unwrap_or((rest, ""));
    let is_name = AFTER_A_NAME.iter().any(|words| after.starts_with(words));
    let mut letters = first.trim_end_matches([':', ',', '.']).chars();
    let is_word = !is_name && letters.all(|letter| letter.is_alphabetic() || letter == '\'');
    if is_word { sentence(rest) } else { rest.to_owned() }
}

/// The fact of what something is a run or a backfill of, in its header.
fn of_task(task: &str) -> Html {
    html! { "of " a href=(task_path(task)) id="task-link" { (task) } }
}

/// The fact of the pipeline something belongs to, in its header.
fn in_pipeline(pipeline: &str) -> Html {
    html! { "in " a href=(format!("/pipelines/{}", path_segment(pipeline))) id="pipeline-link" { (pipeline) } }
}

/// What a schedule shows for its next run when its rule or its dates leave none within the look-ahead.
const NONE_SOON: &str = "None soon";
/// What the next run of a task that is off shows.
const NEVER: &str = "Never: off";

/// What starts a task, in a word or two: "every 5m", "at set times", "after a task".
fn when_it_starts(registry: &Registry, task: &RegisteredTask) -> String {
    match registry.interval_of(task) {
        Some(interval) => format!("every {}", format_duration(interval)),
        None => registry.kind_of(task).label().to_owned(),
    }
}

/// "1 task", "3 tasks".
fn count(count: usize, one: &str, several: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { several })
}

/// What is special about a run beside its status: "2 warnings", "slow", "dry run".
fn run_flags(run: &RunView) -> impl Iterator<Item = String> {
    let warnings = run.warnings.len();
    [
        (warnings > 0).then(|| count(warnings, "warning", "warnings")),
        run.slow.then(|| "slow".to_owned()),
        run.dry_run.then(|| "dry run".to_owned()),
    ]
    .into_iter()
    .flatten()
}

/// What tells a run apart from others, for a page about doing something with it: its task and its date.
fn run_facts(run: &RunView) -> Vec<String> {
    vec![run.task.clone(), format!("for {}", run.for_date)]
}

/// The kind of task an address asks for, on every list that offers one; an empty word asks for any.
fn kind_asked(word: Option<&str>) -> Result<Option<TaskKind>, Error> {
    let Some(word) = word.filter(|word| !word.is_empty()) else { return Ok(None) };
    let kind = TaskKind::ALL.into_iter().find(|kind| kind.word() == word);
    kind.map(Some).ok_or_else(|| Error::BadRequest(format!("`{word}` is not a kind of task")))
}

/// The filter for a kind of task, `offered` being those the page's list can have.
fn kind_filter(kind: Option<TaskKind>, offered: &[TaskKind]) -> Field {
    let options = offered.iter().map(|kind| (kind.word(), kind.label()));
    Field::select("kind", "Kind", kind.map_or("", TaskKind::word), options)
}

/// A word of the API (`cancel_run`, `not_ready`) as people read it: "cancel run".
fn humanize(word: &str) -> String {
    word.replace('_', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasons;

    #[test]
    fn a_reason_beside_its_status_does_not_repeat_it() {
        let beside = |status, reason| beyond_status(status, reason);
        assert_eq!(beside(RunStatus::Succeeded, "Succeeded."), None);
        assert_eq!(
            beside(RunStatus::Succeeded, "Succeeded with a warning: old file."),
            Some("with a warning: old file.")
        );
        assert_eq!(beside(RunStatus::Failed, "Failed: timed out after 30m."), Some("timed out after 30m."));
        assert_eq!(beside(RunStatus::Failed, "Failed on attempt 3 of 3: no."), Some("on attempt 3 of 3: no."));
        assert_eq!(beside(RunStatus::Queued, "Waiting until 17:00."), Some("Waiting until 17:00."));
        assert_eq!(beside(RunStatus::Failed, "Failed"), Some("Failed"));
        assert_eq!(beside(RunStatus::Running, "Runningly odd."), Some("Runningly odd."));

        let sentence = |reason| reason_beside(RunStatus::Failed, reason).unwrap();
        assert_eq!(sentence("Failed: timed out after 30m."), "Timed out after 30m.");
        assert_eq!(sentence("Failed: fetch_prices does not take it."), "fetch_prices does not take it.");
        assert_eq!(sentence("Failed: s3://bucket/key is missing."), "s3://bucket/key is missing.");

        let why = |reason| why_ended(RunStatus::Failed, reason).unwrap();
        assert_eq!(why("Failed on attempt 3 of 3: the exchange answered 503."), "The exchange answered 503.");
        assert_eq!(why("Failed on attempt 3 of 3: failed to connect."), "Failed to connect.");
        assert_eq!(why("Failed: timed out after 30m."), "Timed out after 30m.");
        assert_eq!(why("Failed: on attempt: no."), "On attempt: no.");
    }

    #[test]
    fn a_reason_that_starts_with_a_name_of_one_word_keeps_it_as_written() {
        for (status, reason) in [
            (RunStatus::Skipped, reasons::not_accepted("archive")),
            (RunStatus::Skipped, reasons::skipped_need(&reasons::need_unmet("archive", "for 2026-12-31"))),
            (RunStatus::Skipped, reasons::skipped_off("archive", "no bucket")),
            (RunStatus::Failed, reasons::cannot_dry_run("archive")),
        ] {
            let beside = reason_beside(status, &reason).unwrap();
            assert!(beside.starts_with("archive "), "{beside}");
        }
    }
}
