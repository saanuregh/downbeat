//! Pausing and resuming a task, or one of its schedules.
//!
//! `GET …/pause` asks why and until when, in the definition's zone or until resumed, and posts to
//! `POST …/pause`, which previews and, confirmed, pauses. `POST …/resume` says what resuming does
//! and, confirmed, resumes. `…` is `/tasks/{name}` or `/tasks/{name}/schedules/{schedule}`; each goes back to the
//! task's page.

use crate::rpc::types::PauseKind;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, component, view};

use super::{name, task_path};
use crate::console::components::path_segment;
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act, confirm_then_act};
use crate::console::forms::pause::{pause_form, pause_request, resume_effect};
use crate::console::{Section, operations, session, zone};
use crate::operations::pauses::{pause, resume};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router
        .page(pause_task_form)
        .page(pause_task)
        .page(resume_task)
        .page(pause_schedule_form)
        .page(pause_schedule)
        .page(resume_schedule)
}

path_param!(schedule);

/// What a pause or resume acts on.
struct Target {
    kind: PauseKind,
    name: String,
    /// The task whose page it is on.
    task: String,
}

impl Target {
    fn task(cx: &Cx) -> Target {
        let task = name(cx).to_owned();
        Target { kind: PauseKind::Task, name: task.clone(), task }
    }

    fn schedule(cx: &Cx) -> Target {
        Target { kind: PauseKind::Schedule, name: schedule(cx).to_owned(), task: name(cx).to_owned() }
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

#[page("/(console)/tasks/{name}/pause", with(Section::Tasks))]
async fn pause_task_form(cx: &Cx) -> topcoat::Result<impl View> {
    Ok(view! { pause_page(target: Target::task(cx)) })
}

#[page("/(console)/tasks/{name}/schedules/{schedule}/pause", with(Section::Tasks))]
async fn pause_schedule_form(cx: &Cx) -> topcoat::Result<impl View> {
    Ok(view! { pause_page(target: Target::schedule(cx)) })
}

#[page(POST "/(console)/tasks/{name}/pause", with(Section::Tasks))]
async fn pause_task(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    pause_target(cx, Target::task(cx), fields).await
}

#[page(POST "/(console)/tasks/{name}/schedules/{schedule}/pause", with(Section::Tasks))]
async fn pause_schedule(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    pause_target(cx, Target::schedule(cx), fields).await
}

#[page(POST "/(console)/tasks/{name}/resume", with(Section::Tasks))]
async fn resume_task(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    resume_target(cx, Target::task(cx), fields).await
}

#[page(POST "/(console)/tasks/{name}/schedules/{schedule}/resume", with(Section::Tasks))]
async fn resume_schedule(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    resume_target(cx, Target::schedule(cx), fields).await
}

async fn pause_target(cx: &Cx, target: Target, fields: Fields) -> topcoat::Result<impl View + use<'_>> {
    let (ops, actor, zone) = (operations(cx), session::current(cx).actor(), zone(cx));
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
    let request = pause_request(&fields, zone);
    act(
        cx,
        &action,
        &fields,
        move |mode| async move { pause(ops, &actor, mode, kind, &name, request?).await },
        move |_| done,
    )
    .await
}

async fn resume_target(cx: &Cx, target: Target, fields: Fields) -> topcoat::Result<impl View + use<'_>> {
    let (ops, actor) = (operations(cx), session::current(cx).actor());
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
        cx,
        &action,
        &fields,
        effect,
        move || async move { resume(ops, &actor, kind, &name).await },
        move |_| done,
    )
    .await
}

/// The pause form for `target`, saying what its pause holds.
#[component]
async fn pause_page(cx: &Cx, target: Target) -> topcoat::Result<impl View> {
    let title = format!("Pause {}", target.words());
    let holds = match target.kind {
        PauseKind::Schedule => {
            format!("Stops schedule {} creating runs; the task can still be started by hand.", target.name)
        }
        _ => format!("Holds every run of {}, however it was started. Running ones continue.", target.name),
    };
    let (action, back) = (format!("{}/pause", target.path()), task_path(&target.task));
    Ok(view! { pause_form(title: &title, holds: &holds, action: &action, back: &back) })
}
