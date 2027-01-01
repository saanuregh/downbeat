//! The actions on one run that take nothing but the run: cancel, check now, retry this step, and
//! restart from here. Each shows its preview (check now, a fixed sentence), then on confirm acts and
//! goes on to the run it leaves to look at.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::post;
use uuid::Uuid;

use crate::access::Action as AccessAction;
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, CONFIRM_FIELD, Note, Tone, act, confirm_then_act, confirmed, goes_back};
use crate::console::pages::run_facts;
use crate::console::session::random_token;
use crate::console::{Console, Page, PageCtx, PageError, PageResult, Section};
use crate::operations::start::start;
use crate::operations::{Error, Permit, runs};
use crate::rpc::types::StartRequest;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/runs/{id}/cancel", post(cancel))
        .route("/runs/{id}/check-now", post(check_now))
        .route("/runs/{id}/retry", post(retry))
        .route("/runs/{id}/restart", post(restart))
}

/// The field holding a restart's idempotency key, so a confirm posted twice starts one run.
pub(super) const RESTART_KEY: &str = "restart_key";

async fn cancel(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::CancelRun).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let back = format!("/runs/{run}");
    let facts = about(&page, run, &fields).await.map_err(|error| page.err(error))?;
    let title = format!("Cancel run {}?", crate::reasons::short(run));
    let action =
        Action { title: &title, facts: &facts, confirm: "Cancel the run", tone: Tone::Danger, note: Note::Absent };
    let done = back.clone();
    Ok(act(
        &page,
        &action,
        &back,
        &fields,
        move |mode| async move { runs::cancel_run(ops, permit, mode, run).await },
        move |_| done,
    )
    .await)
}

async fn check_now(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::CheckNow).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let facts = if confirmed(&fields) {
        Vec::new()
    } else {
        let view = runs::run(ops, run).await.map_err(|error| page.err(error))?;
        permit.allowed_on_task(ops.registry(), AccessAction::CheckNow, &view.task).map_err(|error| page.err(error))?;
        run_facts(&view)
    };
    let back = format!("/runs/{run}");
    let title = format!("Check run {} now?", crate::reasons::short(run));
    let action = Action { title: &title, facts: &facts, confirm: "Check now", tone: Tone::Primary, note: Note::Absent };
    let done = back.clone();
    let effect = "Would make the waiting run due now, so what it waits on is checked again at once.".to_owned();
    Ok(confirm_then_act(
        &page,
        &action,
        &back,
        &fields,
        effect,
        move || async move { runs::check_now(ops, permit, run).await },
        move |_| done,
    )
    .await)
}

async fn retry(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::Retry).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let back = format!("/runs/{run}");
    let facts = about(&page, run, &fields).await.map_err(|error| page.err(error))?;
    let title = retry_title(run);
    let action = retry_action(&title, &facts);
    let stay = back.clone();
    let done = move |done: crate::rpc::types::Done| done.run_id.map_or(stay, |new| format!("/runs/{new}"));
    Ok(act(&page, &action, &back, &fields, move |mode| async move { runs::retry(ops, permit, mode, run).await }, done)
        .await)
}

/// Starts the run's task again with the same input and date, in a new chain, even if the same
/// work is queued; a dry run again as a dry run.
async fn restart(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let ops = page.ops();
    let permit = page.session().permit();
    permit.require_any(AccessAction::Start).map_err(|error| page.err(error))?;
    let run_id: Uuid = page.parse_path(&raw)?;
    let run = runs::run(ops, run_id).await.map_err(|error| page.err(error))?;
    permit.allowed_on_task(ops.registry(), AccessAction::Start, &run.task).map_err(|error| page.err(error))?;
    let back = format!("/runs/{run_id}");
    let facts = run_facts(&run);
    let title = format!("Restart a new chain from run {}?", crate::reasons::short(run_id));
    let mut request = StartRequest::new(run.input.clone().unwrap_or_default()).even_if_queued().for_date(run.for_date);
    if run.dry_run {
        request = request.dry_run();
    }
    // Mint an idempotency key on the preview so confirming twice starts one run, without putting
    // random tokens inside the run page's live section.
    let fields = fields.with_default(RESTART_KEY, random_token);
    let idempotency_key = fields.get(RESTART_KEY).map(str::to_owned);
    let task = run.task.clone();
    let action = Action {
        title: &title,
        facts: &facts,
        confirm: if run.dry_run { "Restart as a dry run" } else { "Restart" },
        tone: Tone::Primary,
        note: Note::Absent,
    };
    let done = |started: crate::rpc::types::Started| format!("/runs/{}", started.run_id());
    let restart = move |mode| async move { start(ops, permit, mode, &task, &request, idempotency_key).await };
    Ok(act(&page, &action, &back, &fields, restart, done).await)
}

/// The title of a retry, and what it is of, for a page that comes back when it is refused: a run that is gone is
/// refused as the retry refuses it.
pub(in crate::console::pages) async fn retry_of(
    page: &Page,
    permit: &Permit,
    run: Uuid,
    fields: &Fields,
) -> Result<(String, Vec<String>), PageError> {
    let ops = page.ops();
    let facts = if confirmed(fields) && !goes_back(fields) {
        Vec::new()
    } else {
        match runs::run(ops, run).await {
            Ok(view) => {
                let allowed = permit.allowed_on_task(ops.registry(), AccessAction::Retry, &view.task);
                allowed.map_err(|error| page.err(error))?;
                run_facts(&view)
            }
            Err(Error::NotFound(_)) => Vec::new(),
            Err(error) => return Err(page.err(error)),
        }
    };
    Ok((retry_title(run), facts))
}

fn retry_title(run: Uuid) -> String {
    format!("Retry run {} in its chain?", crate::reasons::short(run))
}

/// What retrying a run asks, wherever it is asked.
pub(in crate::console::pages) fn retry_action<'a>(title: &'a str, facts: &'a [String]) -> Action<'a> {
    Action { title, facts, confirm: "Retry", tone: Tone::Primary, note: Note::Absent }
}

/// For a preview, what the run is; a confirm goes straight on.
async fn about(page: &Page, run: Uuid, fields: &Fields) -> Result<Vec<String>, Error> {
    if fields.get(CONFIRM_FIELD) == Some("yes") {
        return Ok(Vec::new());
    }
    Ok(run_facts(&runs::run(page.ops(), run).await?))
}
