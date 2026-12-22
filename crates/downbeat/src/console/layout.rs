//! The frame around every console page: the document head, the sidebar with the search, the
//! sections and the signed-in person, and the error and not-found pages.
//!
//! A live-section refresh (`X-Downbeat-Partial: 1`) is answered with the page alone, without the
//! frame: `live.js` picks its section's new copy out of it by `id` (see
//! [`components::live`](super::components::live)).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{DOCTYPE, Markup, html};

use super::assets::{favicon_url, keys_url, live_url, style_url};
use super::components::{LOGO, csrf_field, failure, path_segment};
use super::{PageCtx, PageErrorKind, Section};

/// Wraps `body` in the console's document shell (or returns `body` alone for a live refresh) with
/// `status`.
pub(super) fn shell(ctx: &PageCtx, current: Option<Section>, status: StatusCode, body: Markup) -> Response {
    let markup = if ctx.partial {
        body
    } else {
        let title = current.map_or_else(|| "downbeat".to_owned(), |section| format!("{} · downbeat", section.title()));
        let person = &ctx.session;
        let registry = ctx.console.operations.registry();
        html! {
            (DOCTYPE)
            html lang="en" {
                head {
                    meta charset="utf-8";
                    meta name="viewport" content="width=device-width, initial-scale=1";
                    // For scripts and tests that post a form they did not read from a page.
                    meta name="csrf-token" content=(person.csrf_token.as_str());
                    title { (title) }
                    link rel="icon" type="image/svg+xml" href=(favicon_url());
                    link rel="stylesheet" href=(style_url());
                    script src=(live_url()) defer {}
                    script src=(keys_url()) defer {}
                }
                body.app {
                    aside.sidebar {
                        a.brand href="/" { (LOGO) "downbeat" }
                        // Without the keyboard script, the task list is the way to find a task.
                        a.search href="/tasks" data-palette data-test="search" {
                            span { "Search" }
                            kbd { "Ctrl K" }
                        }
                        nav data-test="sections" aria-label="Sections" {
                            @for section in Section::ALL {
                                @let here = current == Some(section);
                                a
                                    href=(section.path())
                                    class=[here.then_some("current")]
                                    data-group-start=[section.starts_group().then_some("")]
                                    aria-current=[here.then_some("page")]
                                    data-key=(section.key())
                                {
                                    (section.title())
                                }
                            }
                        }
                        div.me {
                            span data-test="person" {
                                (person.email.as_str())
                                @if person.signed_in {
                                    " · "
                                    form.inline method="post" action="/auth/sign-out" {
                                        (csrf_field(person))
                                        button.link data-test="sign-out" { "Sign out" }
                                    }
                                } @else {
                                    " · local mode"
                                }
                            }
                        }
                    }
                    main { (body) }
                    // What the command palette offers besides the sections, from the definition
                    // in memory; a template is never shown or run.
                    template id="palette-items" {
                        @for name in registry.tasks.keys() {
                            a href=(format!("/tasks/{}", path_segment(name))) data-kind="Task" { (name) }
                        }
                        @for name in registry.pipelines.keys() {
                            a href=(format!("/pipelines/{}", path_segment(name))) data-kind="Pipeline" { (name) }
                        }
                    }
                }
            }
        }
    };
    (status, markup).into_response()
}

/// Renders an error page inside [`shell`].
pub(super) fn error_page(ctx: &PageCtx, current: Option<Section>, kind: &PageErrorKind) -> Response {
    let (status, heading, message) = match kind {
        PageErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "Page not found", "There is no page at this address.".to_owned())
        }
        PageErrorKind::BadRequest(message) => (StatusCode::BAD_REQUEST, "Not possible", message.clone()),
        PageErrorKind::Operation(error) => failure(error),
    };
    let body = html! {
        h1 data-test="heading" { (heading) }
        p.panel data-test="error" { (message) }
        p { a href="/" { "Back to the overview" } }
    };
    shell(ctx, current, status, body)
}

/// Every address no page serves is answered with the not-found page, inside the frame.
pub(super) async fn not_found(ctx: PageCtx) -> Response {
    error_page(&ctx, None, &PageErrorKind::NotFound)
}
