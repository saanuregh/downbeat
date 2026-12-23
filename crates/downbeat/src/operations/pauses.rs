//! Pausing and resuming schedules, tasks, queues and everything, and the list of active pauses.

use crate::rpc::types::{ActivePause, AuditAction, Page, PageRequest, PauseKind, PauseRequest};
use serde_json::json;

use super::{Acted, Actor, Error, Mode, Operations, bad_cursor, done, known_schedule, page_of, page_size, task};
use crate::rpc::types::Done;
use crate::store::{audit, pauses};
use crate::{reasons, views};

/// Pauses a target until a time or until resumed.
pub(crate) async fn pause(
    ops: &Operations,
    actor: &Actor,
    mode: Mode,
    kind: PauseKind,
    name: &str,
    request: PauseRequest,
) -> Result<Acted, Error> {
    known_target(ops, kind, name)?;
    if request.note.trim().is_empty() {
        return Err(Error::BadRequest("a pause needs a note saying why".to_owned()));
    }
    if request.until.is_none() && !request.until_resumed {
        return Err(Error::BadRequest(
            "give the pause an end time with `until`, or set `until_resumed`: a forgotten pause is a silent outage"
                .to_owned(),
        ));
    }
    if request.until.is_some() && request.until_resumed {
        return Err(Error::BadRequest(
            "give the pause either an end time with `until` or `until_resumed`, not both".to_owned(),
        ));
    }
    if let Some(until) = request.until
        && !crate::store::in_future(&ops.pool, until).await?
    {
        return Err(Error::BadRequest("the pause would end in the past".to_owned()));
    }
    let until_text = reasons::pause_until(request.until);
    if mode == Mode::Preview {
        let effect = match kind {
            PauseKind::Schedule => {
                format!("Would stop schedule {name} creating runs {until_text}. The task can still be started by hand.")
            }
            PauseKind::Task => {
                format!("Would hold every run of {name}, however it was started, {until_text}. Running ones continue.")
            }
            PauseKind::All => format!(
                "Would hold every run of every task {until_text}. Running ones continue; schedules still create runs, which wait."
            ),
            PauseKind::Queue => format!("Would hold every run on queue {name} {until_text}. Running ones continue."),
            PauseKind::Unknown => unreachable!("known_target refuses an unknown kind"),
        };
        return Ok(Acted::preview(vec![effect], Vec::new()));
    }
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    pauses::pause(&mut transaction, kind, name, request.until, by, &request.note).await?;
    let (task, schedule) = match kind {
        PauseKind::Task => (Some(name), None),
        PauseKind::Schedule => (None, Some(name)),
        _ => (None, None),
    };
    audit::record(
        &mut transaction,
        by,
        AuditAction::Pause,
        task,
        None,
        schedule,
        json!({ "kind": kind, "queue": queue_of(kind, name), "note": request.note, "until": request.until }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Acted::done(format!("Paused {until_text}."), None, None))
}

/// Ends a target's pause. A schedule's pause is ended even when this build no longer has the
/// schedule, so a pause left by a removed schedule can be cleared; with no such pause stored, the
/// unknown name is refused as before.
pub(crate) async fn resume(ops: &Operations, actor: &Actor, kind: PauseKind, name: &str) -> Result<Done, Error> {
    let unknown = match known_target(ops, kind, name) {
        Ok(()) => None,
        Err(error) if kind == PauseKind::Schedule => Some(error),
        Err(error) => return Err(error),
    };
    let kind_word = kind.as_str();
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    if !pauses::resume(&mut transaction, kind, name).await? {
        return Err(unknown.unwrap_or_else(|| not_paused(kind_word, name)));
    }
    audit::record(
        &mut transaction,
        by,
        AuditAction::Resume,
        (kind == PauseKind::Task).then_some(name),
        None,
        (kind == PauseKind::Schedule).then_some(name),
        json!({ "kind": kind, "queue": queue_of(kind, name) }),
    )
    .await?;
    transaction.commit().await?;
    Ok(done("Resumed.", None, None))
}

/// The queue a pause names, for its audit entry; a task and a schedule have columns of their own there.
fn queue_of(kind: PauseKind, name: &str) -> Option<&str> {
    (kind == PauseKind::Queue).then_some(name)
}

fn not_paused(kind_word: &str, name: &str) -> Error {
    Error::Conflict(format!("{kind_word} {name} is not paused"))
}

/// Refuses a target this build does not have.
pub(crate) fn known_target(ops: &Operations, kind: PauseKind, name: &str) -> Result<(), Error> {
    match kind {
        PauseKind::Schedule => known_schedule(&ops.registry, name).map(|_| ()),
        PauseKind::Task => task(&ops.registry, name).map(|_| ()),
        PauseKind::Queue => {
            if ops.registry.uses_queue(name) {
                Ok(())
            } else {
                Err(Error::NotFound(reasons::unused_queue(name)))
            }
        }
        // Any other name would hold every run and show nowhere.
        PauseKind::All if name != PauseKind::EVERYTHING => {
            Err(Error::NotFound(format!("the pause of everything is named {}, not {name}", PauseKind::EVERYTHING)))
        }
        PauseKind::All => Ok(()),
        PauseKind::Unknown => Err(Error::BadRequest("a pause of an unknown kind".to_owned())),
    }
}

/// The active pauses, by kind and then name, which the primary key orders, so the pause of
/// everything comes first.
pub(crate) async fn pauses(ops: &Operations, page: &PageRequest) -> Result<Page<ActivePause>, Error> {
    let size = page_size(page);
    let after = page.cursor.as_deref().map(|text| text.split_once('/').ok_or_else(bad_cursor)).transpose()?;
    let rows = pauses::active_page(&ops.pool, after, size + 1).await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let (kind, name) = (row.kind, row.name.clone());
            ActivePause { kind, name, pause: views::pause(row) }
        })
        .collect();
    Ok(page_of(items, size, |item: &ActivePause| format!("{}/{}", item.kind.as_str(), item.name)))
}
