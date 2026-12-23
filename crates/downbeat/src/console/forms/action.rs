//! The preview-then-confirm flow every action page uses.
//!
//! An action handler takes [`PageCtx`] and [`Fields`], binds its [`Section`](crate::console::Section),
//! and hands its posted [`Fields`] and operation to [`act`], or to [`confirm_then_act`] for an
//! operation with nothing to preview:
//!
//! 1. Without `confirm=yes`, [`act`] runs the operation with [`Mode::Preview`], which changes
//!    nothing, and the page shows what it would do (its `effects`, and any `false_conditions`);
//!    [`confirm_then_act`] shows the page's own sentence instead. Either way the page has a form
//!    that posts the same fields again with `confirm=yes`, a note field when the action takes one,
//!    and Back.
//! 2. With `confirm=yes`, the operation runs (with [`Mode::Apply`]) and the browser is sent on
//!    (`303 See Other`) to the address `done` gives for its result.
//! 3. When the operation refuses or fails, the page shows why, with Back.
//!
//! An action posted from a form a person types into uses [`act_or_form`], where a refusal and Back
//! both show that form again with what was typed.

use std::future::Future;

use axum::http::StatusCode;
use axum::response::Response;
use maud::html;

use super::Fields;
use crate::console::Page;
use crate::console::components::{csrf_field, failure, heading};
use crate::console::session::CSRF_FIELD;
use crate::operations::{Acted, Error, Mode};

/// The field that says the person confirmed what the preview showed.
pub(crate) const CONFIRM_FIELD: &str = "confirm";
/// The field the preview's Back button posts, to see the action's form again.
const BACK_FIELD: &str = "back";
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
/// `back` is where Back goes, the page the action was started from; `run` calls the operation in
/// the mode it is given; `done` says where to go after it applied.
pub(crate) async fn act<T, Run, Fut, Done>(
    page: &Page,
    action: &Action<'_>,
    back: &str,
    fields: &Fields,
    run: Run,
    done: Done,
) -> Response
where
    Run: FnOnce(Mode) -> Fut,
    Fut: Future<Output = Result<Acted<T>, Error>>,
    Done: FnOnce(T) -> String,
{
    match moved_on(fields, run, done).await {
        Ok(moved) => moved,
        Err(shown) => render_action(page, action, Some(back), fields, shown),
    }
}

/// As [`act`], for an action posted from a form a person types into: a refusal and Back show that
/// form again, as `form` renders it with a status and a refusal's sentence, so nothing typed is lost.
pub(crate) async fn act_or_form<T, Run, Fut, Done, Form, FormFut>(
    page: &Page,
    action: &Action<'_>,
    fields: &Fields,
    run: Run,
    done: Done,
    form: Form,
) -> Response
where
    Run: FnOnce(Mode) -> Fut,
    Fut: Future<Output = Result<Acted<T>, Error>>,
    Done: FnOnce(T) -> String,
    Form: FnOnce(StatusCode, Option<String>) -> FormFut,
    FormFut: Future<Output = Response>,
{
    if fields.get(BACK_FIELD).is_some() {
        return form(StatusCode::OK, None).await;
    }
    match moved_on(fields, run, done).await {
        Ok(moved) => moved,
        Err(Shown::Refused(status, message)) => form(status, Some(message)).await,
        Err(shown) => render_action(page, action, None, fields, shown),
    }
}

/// Runs the action in the mode the fields ask for: the redirect after it applied, or what the
/// page shows instead.
async fn moved_on<T, Run, Fut, Done>(fields: &Fields, run: Run, done: Done) -> Result<Response, Shown>
where
    Run: FnOnce(Mode) -> Fut,
    Fut: Future<Output = Result<Acted<T>, Error>>,
    Done: FnOnce(T) -> String,
{
    let confirmed = fields.get(CONFIRM_FIELD) == Some("yes");
    match run(if confirmed { Mode::Apply } else { Mode::Preview }).await {
        Ok(Acted::Done(result)) => Ok(Page::see_other(&done(result))),
        Ok(Acted::Previewed(preview)) => {
            Err(Shown::Preview { effects: preview.effects, false_conditions: preview.false_conditions })
        }
        Err(error) => Err(refused(&error)),
    }
}

/// Why a form's action was refused, when it was, above the form shown again.
pub(crate) fn refusal(message: Option<&str>) -> maud::Markup {
    html! {
        @if let Some(message) = message {
            div.panel.failed data-test="refused" {
                p { (message) }
            }
        }
    }
}

/// The same flow for an operation with nothing to preview: unconfirmed, the page shows `effect`;
/// confirmed, `run` does the action.
pub(crate) async fn confirm_then_act<T, Run, Fut, Done>(
    page: &Page,
    action: &Action<'_>,
    back: &str,
    fields: &Fields,
    effect: String,
    run: Run,
    done: Done,
) -> Response
where
    Run: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, Error>>,
    Done: FnOnce(T) -> String,
{
    let shown = if fields.get(CONFIRM_FIELD) == Some("yes") {
        match run().await {
            Ok(result) => return Page::see_other(&done(result)),
            Err(error) => refused(&error),
        }
    } else {
        Shown::Preview { effects: vec![effect], false_conditions: Vec::new() }
    };
    render_action(page, action, Some(back), fields, shown)
}

fn refused(error: &Error) -> Shown {
    let (status, _, message) = failure(error);
    Shown::Refused(status, message)
}

/// The action's page: what it would do with the confirm form, or why it was refused. Back leads to
/// `back`, or without one posts the fields back to the action's form.
fn render_action(page: &Page, action: &Action<'_>, back: Option<&str>, fields: &Fields, shown: Shown) -> Response {
    let button = match action.tone {
        Tone::Primary => "primary",
        Tone::Danger => "danger",
    };
    let address = page.address();
    let note_value = fields.get(NOTE_FIELD).unwrap_or_default();
    let kept = fields.iter().filter(|(name, _)| {
        *name != CSRF_FIELD && *name != CONFIRM_FIELD && !(action.note != Note::Absent && *name == NOTE_FIELD)
    });
    let status = match &shown {
        Shown::Preview { .. } => StatusCode::OK,
        Shown::Refused(status, _) => *status,
    };
    let back = html! {
        @match back {
            Some(back) => { a.button href=(back) data-test="back" { "Back" } }
            // Without `formnovalidate` the browser would ask for a required note before going back.
            None => { button name=(BACK_FIELD) value="yes" formnovalidate data-test="back" { "Back" } }
        }
    };
    let body = html! {
        (heading(page.clock(), action.title, action.subtitle))
        @match shown {
            Shown::Preview { effects, false_conditions } => {
                div.panel data-test="preview" {
                    b { "This will:" }
                    ul data-test="effects" {
                        @for effect in effects {
                            li { (effect) }
                        }
                    }
                    @if !false_conditions.is_empty() {
                        b { "These conditions are false now:" }
                        ul data-test="false-conditions" {
                            @for condition in false_conditions {
                                li { (condition) }
                            }
                        }
                    }
                    form method="post" action=(address) data-test="confirm-form" {
                        @for (name, value) in kept {
                            input type="hidden" name=(name) value=(value);
                        }
                        (csrf_field(page.session()))
                        @if action.note != Note::Absent {
                            label for="note" { "Note (kept in the audit)" }
                            input
                                id="note"
                                type="text"
                                name=(NOTE_FIELD)
                                value=(note_value)
                                data-test="note"
                                required[action.note == Note::Required];
                        }
                        div.actions {
                            // The button carries the field, so that Back never confirms, even when a server
                            // that does not know its field answers it, as in a rolling deploy.
                            button class=(button) name=(CONFIRM_FIELD) value="yes" data-test="confirm" { (action.confirm) }
                            (back)
                        }
                    }
                }
            }
            Shown::Refused(_, message) => {
                div.panel.failed data-test="refused" {
                    p { (message) }
                    (back)
                }
            }
        }
    };
    page.titled(action.title).render(status, body)
}

/// What the page shows instead of moving on.
enum Shown {
    Preview {
        effects: Vec<String>,
        false_conditions: Vec<String>,
    },
    /// The status and the sentence of a refusal or failure.
    Refused(StatusCode, String),
}
