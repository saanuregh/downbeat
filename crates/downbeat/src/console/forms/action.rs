//! The preview-then-confirm flow every action page uses.
//!
//! An action page is a `#[page(POST "…")]` that hands its posted [`Fields`] and its operation to
//! [`act`], or to [`confirm_then_act`] for an operation with nothing to preview:
//!
//! 1. Without `confirm=yes`, [`act`] runs the operation with [`Mode::Preview`], which changes
//!    nothing, and the page shows what it would do (its `effects`, and any `false_conditions`);
//!    [`confirm_then_act`] shows the page's own sentence instead. Either way the page has a form
//!    that posts the same fields again with `confirm=yes`, a note field when the action takes one,
//!    and a Back link.
//! 2. With `confirm=yes`, the operation runs (with [`Mode::Apply`]) and the browser is sent on
//!    (`303 See Other`) to the address `done` gives for its result.
//! 3. When the operation refuses or fails, the page shows why, with the Back link.
//!
//! ```ignore
//! #[page(POST "/(console)/runs/{id}/cancel", with(Section::Runs))]
//! async fn cancel(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
//!     let id = *run_id(cx)?;
//!     let (ops, actor) = (operations(cx), session::current(cx).actor());
//!     let title = format!("Cancel run {id}?");
//!     let back = format!("/runs/{id}");
//!     let action = Action { title: &title, subtitle: None, confirm: "Cancel the run", tone: Tone::Danger,
//!                           back: &back, note: Note::Absent };
//!     let done = back.clone();
//!     let cancel = move |mode| async move { runs::cancel_run(ops, &actor, mode, id).await };
//!     act(cx, &action, &fields, cancel, move |_| done).await
//! }
//! ```

use std::future::Future;

use topcoat::context::Cx;
use topcoat::router::StatusCode;
use topcoat::router::error::see_other;
use topcoat::view::{View, view};

use super::Fields;
use crate::console::components::{csrf_field, current_address, failure, heading};
use crate::console::session::CSRF_FIELD;
use crate::operations::{Acted, Error, Mode};

/// The field that says the person confirmed what the preview showed.
pub(crate) const CONFIRM_FIELD: &str = "confirm";
/// The field holding the note an action keeps in the audit.
pub(crate) const NOTE_FIELD: &str = "note";

/// What an action page says about its action.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Action<'a> {
    /// The page's heading, a question such as "Cancel run 3f2a91c0?".
    pub(crate) title: &'a str,
    /// A line under the heading, such as the run's task and date.
    pub(crate) subtitle: Option<&'a str>,
    /// The confirm button's label, such as "Cancel the run".
    pub(crate) confirm: &'a str,
    pub(crate) tone: Tone,
    /// Where Back goes: the page the action was started from.
    pub(crate) back: &'a str,
    pub(crate) note: Note,
}

/// How the confirm button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Primary,
    /// For an action that stops or throws away work.
    Danger,
}

/// Whether the confirm form asks for a note ([`NOTE_FIELD`]), which the operation reads from the
/// fields itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Note {
    /// The action takes no note.
    Absent,
    /// The operation refuses without one, as a pause does.
    Required,
}

/// Runs the action's preview or, confirmed, the action itself; see the module's description.
/// `run` calls the operation in the mode it is given; `done` says where to go after it applied.
pub(crate) async fn act<'cx, T, Run, Fut, Done>(
    cx: &'cx Cx,
    action: &Action<'_>,
    fields: &Fields,
    run: Run,
    done: Done,
) -> topcoat::Result<impl View + use<'cx, T, Run, Fut, Done>>
where
    Run: FnOnce(Mode) -> Fut,
    Fut: Future<Output = Result<Acted<T>, Error>>,
    Done: FnOnce(T) -> String,
{
    let confirmed = fields.get(CONFIRM_FIELD) == Some("yes");
    let answer = run(if confirmed { Mode::Apply } else { Mode::Preview }).await;
    let shown = match answer {
        Ok(Acted::Done(result)) => return Err(see_other(done(result)).into()),
        Ok(Acted::Previewed(preview)) => {
            Shown::Preview { effects: preview.effects, false_conditions: preview.false_conditions }
        }
        Err(error) => refused(&error),
    };
    Ok(page(cx, action, fields, shown))
}

/// The same flow for an operation with nothing to preview: unconfirmed, the page shows `effect`;
/// confirmed, `run` does the action.
pub(crate) async fn confirm_then_act<'cx, T, Run, Fut, Done>(
    cx: &'cx Cx,
    action: &Action<'_>,
    fields: &Fields,
    effect: String,
    run: Run,
    done: Done,
) -> topcoat::Result<impl View + use<'cx, T, Run, Fut, Done>>
where
    Run: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, Error>>,
    Done: FnOnce(T) -> String,
{
    let shown = if fields.get(CONFIRM_FIELD) == Some("yes") {
        match run().await {
            Ok(result) => return Err(see_other(done(result)).into()),
            Err(error) => refused(&error),
        }
    } else {
        Shown::Preview { effects: vec![effect], false_conditions: Vec::new() }
    };
    Ok(page(cx, action, fields, shown))
}

fn refused(error: &Error) -> Shown {
    let (status, _, message) = failure(error);
    Shown::Refused((status, message))
}

/// The action's page: what it would do with the confirm form, or why it was refused.
fn page<'cx>(cx: &'cx Cx, action: &Action<'_>, fields: &Fields, shown: Shown) -> impl View + use<'cx> {
    let (title, subtitle) = (action.title.to_owned(), action.subtitle.map(str::to_owned));
    let (confirm, back, note) = (action.confirm.to_owned(), action.back.to_owned(), action.note);
    let button = match action.tone {
        Tone::Primary => "primary",
        Tone::Danger => "danger",
    };
    let address = current_address(cx);
    let note_value = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let kept: Vec<(String, String)> = fields
        .iter()
        .filter(|(name, _)| {
            *name != CSRF_FIELD && *name != CONFIRM_FIELD && !(note != Note::Absent && *name == NOTE_FIELD)
        })
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    view! {
        heading(title: &title, subtitle: subtitle.as_deref())
        match shown {
            Shown::Preview { effects, false_conditions } => {
                <div class="panel" data-test="preview">
                    <b>"This will:"</b>
                    <ul data-test="effects">
                        for effect in effects {
                            <li>(effect)</li>
                        }
                    </ul>
                    if !false_conditions.is_empty() {
                        <b>"These conditions are false now:"</b>
                        <ul data-test="false-conditions">
                            for condition in false_conditions {
                                <li>(condition)</li>
                            }
                        </ul>
                    }
                    <form method="post" action=(address) data-test="confirm-form">
                        for (name, value) in kept {
                            <input type="hidden" name=(name) value=(value)>
                        }
                        csrf_field()
                        <input type="hidden" name=(CONFIRM_FIELD) value="yes">
                        if note != Note::Absent {
                            <label for="note">"Note (kept in the audit)"</label>
                            <input
                                id="note"
                                type="text"
                                name=(NOTE_FIELD)
                                value=(note_value)
                                data-test="note"
                                required=(note == Note::Required)
                            >
                        }
                        <div class="actions">
                            <button class=(button) data-test="confirm">(confirm)</button>
                            <a class="button" href=(back) data-test="back">"Back"</a>
                        </div>
                    </form>
                </div>
            },
            Shown::Refused((status, message)) => {
                (status)
                <div class="panel failed" data-test="refused">
                    <p>(message)</p>
                    <a class="button" href=(back) data-test="back">"Back"</a>
                </div>
            },
        }
    }
}

/// What the page shows instead of moving on.
enum Shown {
    Preview {
        effects: Vec<String>,
        false_conditions: Vec<String>,
    },
    /// The status and the sentence of a refusal or failure.
    Refused((StatusCode, String)),
}
