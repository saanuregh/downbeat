//! Pausing and resuming a task, or one of its schedules.
//!
//! `GET …/pause` asks why and until when, in the definition's zone or until resumed, and posts to
//! `POST …/pause`, which previews and, confirmed, pauses. `POST …/resume` says what resuming does
//! and, confirmed, resumes. `…` is `/tasks/{name}` or `/tasks/{name}/schedules/{schedule}`; each goes back to the
//! task's page.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::{get, post};
use maud::Markup;

use super::task_path;
use crate::console::components::path_segment;
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act, confirm_then_act};
use crate::console::forms::pause::{pause_form, pause_request, resume_effect};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::pauses::{pause, resume};
use crate::rpc::types::PauseKind;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/tasks/{name}/pause", get(pause_task_form).post(pause_task))
        .route("/tasks/{name}/resume", post(resume_task))
        .route("/tasks/{name}/schedules/{schedule}/pause", get(pause_schedule_form).post(pause_schedule))
        .route("/tasks/{name}/schedules/{schedule}/resume", post(resume_schedule))
}

/// What a pause or resume acts on.
struct Target {
    kind: PauseKind,
    name: String,
    /// The task whose page it is on.
    task: String,
}

impl Target {
    fn task(task: String) -> Target {
        Target { kind: PauseKind::Task, name: task.clone(), task }
    }

    fn schedule(task: String, schedule: String) -> Target {
        Target { kind: PauseKind::Schedule, name: schedule, task }
    }

    /// Its address under the task's page.
    fn path(&self) -> String {
        match self.kind {
            PauseKind::Schedule => format!("{}/schedules/{}", task_path(&self.task), path_segment(&self.name)),
            _ => task_path(&self.task),
        }
    }

    fn words(&self) -> String {
        format!("{} {}", self.kind.as_str(), self.name)
    }
}

async fn pause_task_form(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    page.ok(pause_page(&page, &Target::task(name)))
}

async fn pause_schedule_form(ctx: PageCtx, Path((name, schedule)): Path<(String, String)>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    page.ok(pause_page(&page, &Target::schedule(name, schedule)))
}

async fn pause_task(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> Response {
    pause_target(&ctx.section(Section::Tasks), Target::task(name), &fields).await
}

async fn pause_schedule(ctx: PageCtx, Path((name, schedule)): Path<(String, String)>, fields: Fields) -> Response {
    pause_target(&ctx.section(Section::Tasks), Target::schedule(name, schedule), &fields).await
}

async fn resume_task(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> Response {
    resume_target(&ctx.section(Section::Tasks), Target::task(name), &fields).await
}

async fn resume_schedule(ctx: PageCtx, Path((name, schedule)): Path<(String, String)>, fields: Fields) -> Response {
    resume_target(&ctx.section(Section::Tasks), Target::schedule(name, schedule), &fields).await
}

async fn pause_target(page: &Page, target: Target, fields: &Fields) -> Response {
    let (ops, actor, zone) = (page.ops(), page.session().actor(), page.zone());
    let title = format!("Pause {}?", target.words());
    let back = task_path(&target.task);
    let action = Action {
        title: &title,
        subtitle: None,
        confirm: "Pause",
        tone: Tone::Danger,
        back: &back,
        note: Note::Required,
    };
    let (kind, name, done) = (target.kind, target.name, back.clone());
    let request = pause_request(fields, zone);
    act(
        page,
        &action,
        fields,
        move |mode| async move { pause(ops, &actor, mode, kind, &name, request?).await },
        move |_| done,
    )
    .await
}

async fn resume_target(page: &Page, target: Target, fields: &Fields) -> Response {
    let (ops, actor) = (page.ops(), page.session().actor());
    let title = format!("Resume {}?", target.words());
    let back = task_path(&target.task);
    let action = Action {
        title: &title,
        subtitle: None,
        confirm: "Resume",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let (kind, name, done) = (target.kind, target.name, back.clone());
    let effect = resume_effect(kind, &name);
    confirm_then_act(
        page,
        &action,
        fields,
        effect,
        move || async move { resume(ops, &actor, kind, &name).await },
        move |_| done,
    )
    .await
}

/// The pause form for `target`, saying what its pause holds.
fn pause_page(page: &Page, target: &Target) -> Markup {
    let title = format!("Pause {}", target.words());
    let holds = match target.kind {
        PauseKind::Schedule => {
            format!("Stops schedule {} creating runs; the task can still be started by hand.", target.name)
        }
        _ => format!("Holds every run of {}, however it was started. Running ones continue.", target.name),
    };
    let (action, back) = (format!("{}/pause", target.path()), task_path(&target.task));
    pause_form(page, &title, &holds, &action, &back)
}
