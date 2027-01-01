//! The rows beside the tasks that are not done: a queue whose runs wait, a pause, and a run.

use jiff::SignedDuration;
use maud::html;

use super::super::words::sentence_middle;
use super::{Line, WorkList, named};
use crate::access::Action as AccessAction;
use crate::console::components::{breakable, csrf_field, day_name, duration, path_segment, sentence, with_query};
use crate::console::pages::pause::pause_path;
use crate::console::pages::queues::QUEUES;
use crate::console::pages::task::task_path;
use crate::operations::pauses;
use crate::reasons;
use crate::rpc::types::{ActivePause, PauseKind, QueueView, RunView};

impl WorkList<'_> {
    /// A queue in which runs have waited long for a free slot, and what takes its slots.
    pub(super) fn queue(&self, queue: &QueueView) -> Line {
        let slots: i64 = queue.workers.iter().map(|worker| worker.slots).sum();
        let taken: Vec<&str> = self
            .overview
            .running
            .items
            .iter()
            .filter(|run| run.queue == queue.name)
            .map(|run| run.task.as_str())
            .collect();
        let waits = if queue.queued == 1 { "1 run waits.".to_owned() } else { format!("{} runs wait.", queue.queued) };
        let slots = match (slots, taken.is_empty()) {
            (0, _) => "No worker serves it.".to_owned(),
            (_, true) => String::new(),
            (1, false) => format!("Its only slot is taken by {}.", named(&taken)),
            (slots, false) => format!("Its {slots} slots are taken by {}.", named(&taken)),
        };
        let seconds = queue.longest_wait_seconds.unwrap_or(0);
        let id = path_segment(&queue.name);
        Line {
            mark: ("wait", "waiting"),
            name: html! { a href=(with_query(&with_query("/runs", "queue", Some(&queue.name)), "status", Some("queued"))) id=(format!("queue-{id}")) { "queue " (queue.name) } },
            why: html! { (waits) " " (slots) },
            measure: html! { b { (duration(seconds)) } "the longest wait" },
            when: html! { (self.moment(self.now() - SignedDuration::from_secs(seconds))) },
            when_is: "since",
            act: html! { a.button href=(QUEUES) id=(format!("act-queue-{id}")) data-key="r" { "Queues" } },
            test: "waiting-queue",
            ..Line::default()
        }
    }

    pub(super) fn pause(&self, active: &ActivePause) -> Line {
        let (clock, now) = (self.page.clock(), self.now());
        let pause = &active.pause;
        let id = format!("{}-{}", active.kind.as_str(), path_segment(&active.name));
        let registry = self.page.ops().registry();
        let named = |text: String, link: Option<String>| {
            html! {
                @match link {
                    Some(link) => a href=(link) id=(format!("paused-{id}")) { (text) },
                    None => span.name { (text) },
                }
            }
        };
        let name = active.name.as_str();
        let (name, strip) = match active.kind {
            PauseKind::All => (named("Everything".to_owned(), Some(QUEUES.to_owned())), html! {}),
            PauseKind::Task => (named(name.to_owned(), Some(task_path(name))), self.strip(name)),
            PauseKind::Schedule => {
                let task = registry.schedules.get(name).map(|schedule| schedule.task);
                (named(format!("schedule {name}"), task.map(task_path)), task.map_or_default(|task| self.strip(task)))
            }
            PauseKind::Queue => (named(format!("queue {name}"), Some(QUEUES.to_owned())), html! {}),
            PauseKind::Unknown => (named(name.to_owned(), None), html! {}),
        };
        let permit = self.page.session().permit();
        // What the definition no longer has cannot be resumed, but for a schedule.
        let is_there = active.kind == PauseKind::Schedule
            || pauses::known_target(self.page.ops(), active.kind, &active.name).is_ok();
        let may_resume =
            is_there && permit.allowed_on_pause(registry, AccessAction::Resume, active.kind, &active.name).is_ok();
        let until = pause.until.map_or_else(|| "resumed".to_owned(), |at| clock.short(at, now));
        Line {
            mark: ("wait", "paused"),
            name,
            why: html! { "Paused by " (self.words().who(&pause.paused_by)) " until " (until) ": " (pause.note) },
            strip,
            measure: html! { b { (duration((now - pause.paused_at).as_secs())) } },
            when: html! { (self.moment(pause.paused_at)) },
            when_is: "since",
            act: html! {
                @if may_resume {
                    form.inline method="post" action=(format!("{}/resume", pause_path(active.kind, &active.name))) {
                        (csrf_field(self.page.session()))
                        button id=(format!("resume-{id}")) data-key="r" data-test="resume" { "Resume…" }
                    }
                }
            },
            test: "paused-row",
            ..Line::default()
        }
    }

    pub(super) fn running(&self, run: &RunView) -> Line {
        let started = run.started_at.unwrap_or(run.created_at);
        let usual = run.expected_seconds.map(|seconds| format!("usually {}", duration(seconds)));
        Line {
            mark: if run.slow { ("wait", "running, slow") } else { ("run", "running") },
            name: html! {
                a href=(task_path(&run.task)) id=(format!("running-task-{}", run.run_id)) data-test="task" { (breakable(&run.task)) }
                @if run.dry_run { span.due { "dry run" } }
            },
            why: html! {
                @match &run.progress {
                    Some(progress) => { (sentence(progress)) }
                    None => { "For " (sentence_middle(&day_name(run.for_date, self.overview.today))) "." }
                }
            },
            strip: self.strip(&run.task),
            measure: html! {
                b { (duration((self.now() - started).as_secs())) }
                @if run.slow { span.slow data-test="slow" { "slow" } @if usual.is_some() { ", " } }
                @if let Some(usual) = usual { (usual) }
            },
            when: html! {
                a.quiet-link href=(format!("/runs/{}", run.run_id)) id=(format!("running-run-{}", run.run_id)) data-test="run" aria-label=(format!("Run {}, started", reasons::short(run.run_id))) { (self.moment(started)) }
            },
            when_is: "started",
            test: "running-row",
            ..Line::default()
        }
    }
}
