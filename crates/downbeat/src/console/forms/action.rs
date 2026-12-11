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
//!    and a Back link.
//! 2. With `confirm=yes`, the operation runs (with [`Mode::Apply`]) and the browser is sent on
//!    (`303 See Other`) to the address `done` gives for its result.
//! 3. When the operation refuses or fails, the page shows why, with the Back link.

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
pub(crate) async fn act<T, Run, Fut, Done>(
    page: &Page,
    action: &Action<'_>,
    fields: &Fields,
    run: Run,
    done: Done,
) -> Response
where
    Run: FnOnce(Mode) -> Fut,
    Fut: Future<Output = Result<Acted<T>, Error>>,
    Done: FnOnce(T) -> String,
{
    let confirmed = fields.get(CONFIRM_FIELD) == Some("yes");
    let answer = run(if confirmed { Mode::Apply } else { Mode::Preview }).await;
    let shown = match answer {
        Ok(Acted::Done(result)) => return Page::see_other(&done(result)),
        Ok(Acted::Previewed(preview)) => {
            Shown::Preview { effects: preview.effects, false_conditions: preview.false_conditions }
        }
        Err(error) => refused(&error),
    };
    render_action(page, action, fields, shown)
}

/// The same flow for an operation with nothing to preview: unconfirmed, the page shows `effect`;
/// confirmed, `run` does the action.
pub(crate) async fn confirm_then_act<T, Run, Fut, Done>(
    page: &Page,
    action: &Action<'_>,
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
    render_action(page, action, fields, shown)
}

fn refused(error: &Error) -> Shown {
    let (status, _, message) = failure(error);
    Shown::Refused(status, message)
}

/// The action's page: what it would do with the confirm form, or why it was refused.
fn render_action(page: &Page, action: &Action<'_>, fields: &Fields, shown: Shown) -> Response {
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
                        input type="hidden" name=(CONFIRM_FIELD) value="yes";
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
                            button class=(button) data-test="confirm" { (action.confirm) }
                            a.button href=(action.back) data-test="back" { "Back" }
                        }
                    }
                }
            }
            Shown::Refused(_, message) => {
                div.panel.failed data-test="refused" {
                    p { (message) }
                    a.button href=(action.back) data-test="back" { "Back" }
                }
            }
        }
    };
    page.render(status, body)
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
