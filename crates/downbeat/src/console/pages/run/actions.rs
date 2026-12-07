//! The actions on one run that take nothing but the run: cancel, check now, retry this step, and
//! restart from here. Each shows its preview (check now, a fixed sentence), then on confirm acts and
//! goes on to the run it leaves to look at.

use crate::rpc::types::StartRequest;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page};
use topcoat::view::View;
use uuid::Uuid;

use super::{id, title};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, CONFIRM_FIELD, Note, Tone, act, confirm_then_act};
use crate::console::session;
use crate::console::{Section, operations};
use crate::operations::start::{Idempotency, start};
use crate::operations::{Error, runs};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(cancel).page(check_now).page(retry).page(restart)
}

/// The field holding a restart's idempotency key, so a confirm posted twice starts one run.
pub(super) const RESTART_KEY: &str = "restart_key";

#[page(POST "/(console)/runs/{id}/cancel", with(Section::Runs))]
async fn cancel(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let run = *id(cx)?;
    let (ops, actor) = (operations(cx), session::current(cx).actor());
    let (back, subtitle) = about(cx, run, &fields).await?;
    let title = format!("Cancel run {}?", crate::reasons::short(run));
    let action = Action {
        title: &title,
        subtitle: subtitle.as_deref(),
        confirm: "Cancel the run",
        tone: Tone::Danger,
        back: &back,
        note: Note::Absent,
    };
    let done = back.clone();
    act(cx, &action, &fields, move |mode| async move { runs::cancel_run(ops, &actor, mode, run).await }, move |_| done)
        .await
}

#[page(POST "/(console)/runs/{id}/check-now", with(Section::Runs))]
async fn check_now(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let run = *id(cx)?;
    let (ops, actor) = (operations(cx), session::current(cx).actor());
    let (back, subtitle) = about(cx, run, &fields).await?;
    let title = format!("Check run {} now?", crate::reasons::short(run));
    let action = Action {
        title: &title,
        subtitle: subtitle.as_deref(),
        confirm: "Check now",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let done = back.clone();
    let effect = "Would make the waiting run due now, so what it waits on is checked again at once.".to_owned();
    confirm_then_act(
        cx,
        &action,
        &fields,
        effect,
        move || async move { runs::check_now(ops, &actor, run).await },
        move |_| done,
    )
    .await
}

#[page(POST "/(console)/runs/{id}/retry", with(Section::Runs))]
async fn retry(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let run = *id(cx)?;
    let (ops, actor) = (operations(cx), session::current(cx).actor());
    let (back, subtitle) = about(cx, run, &fields).await?;
    let title = format!("Retry run {} in its chain?", crate::reasons::short(run));
    let action = Action {
        title: &title,
        subtitle: subtitle.as_deref(),
        confirm: "Retry",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let stay = back.clone();
    let done = move |done: crate::rpc::types::Done| done.run_id.map_or(stay, |new| format!("/runs/{new}"));
    act(cx, &action, &fields, move |mode| async move { runs::retry(ops, &actor, mode, run).await }, done).await
}

/// Starts the run's task again with the same input and date, in a new chain, even if the same
/// work is queued.
#[page(POST "/(console)/runs/{id}/restart", with(Section::Runs))]
async fn restart(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let run_id = *id(cx)?;
    let ops = operations(cx);
    let person = session::current(cx);
    let actor = person.actor();
    let run = runs::run(ops, run_id).await?;
    let back = format!("/runs/{run_id}");
    let subtitle = super::title(&run);
    let title = format!("Restart a new chain from {}?", run.task);
    let mut request = StartRequest::new(run.input.clone().unwrap_or_default()).even_if_queued();
    if let Some(date) = run.for_date {
        request = request.for_date(date);
    }
    // The run page's button carries a new key, which the confirm form posts again.
    let idempotency = fields.get(RESTART_KEY).map(|key| Idempotency::of(&person.actor(), key.to_owned()));
    let task = run.task.clone();
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle),
        confirm: "Restart",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let done = |started: crate::rpc::types::Started| format!("/runs/{}", started.run_id());
    let restart = move |mode| async move { start(ops, &actor, mode, &task, &request, idempotency).await };
    act(cx, &action, &fields, restart, done).await
}

/// Where Back goes, and, for a preview, the line naming the run; a confirm goes straight on.
async fn about(cx: &Cx, run: Uuid, fields: &Fields) -> Result<(String, Option<String>), Error> {
    let back = format!("/runs/{run}");
    if fields.get(CONFIRM_FIELD) == Some("yes") {
        return Ok((back, None));
    }
    let view = runs::run(operations(cx), run).await?;
    Ok((back, Some(title(&view))))
}
