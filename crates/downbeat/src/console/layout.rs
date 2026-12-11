//! The frame around every console page: the document head, the top bar with the sections and the
//! signed-in person, and the error and not-found pages.
//!
//! A request from htmx (`HX-Request`), which only a live section's refresh sends, is answered
//! with the page alone, without the frame: the section picks its own new copy out of it
//! (`hx-select`, see [`components::live`](super::components::live)).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{DOCTYPE, Markup, html};

use super::assets::{htmx_url, style_url};
use super::components::{csrf_field, failure};
use super::{PageCtx, PageErrorKind, Section};

/// Wraps `body` in the console's document shell (or returns `body` alone for an htmx request) with
/// `status`.
pub(super) fn shell(ctx: &PageCtx, current: Option<Section>, status: StatusCode, body: Markup) -> Response {
    let markup = if ctx.hx_request {
        body
    } else {
        let title = current.map_or_else(|| "downbeat".to_owned(), |section| format!("{} · downbeat", section.title()));
        let person = &ctx.session;
        html! {
            (DOCTYPE)
            html lang="en" {
                head {
                    meta charset="utf-8";
                    meta name="viewport" content="width=device-width, initial-scale=1";
                    // No inline styles or `eval`: the console's CSP allows neither.
                    meta name="htmx-config" content=r#"{"includeIndicatorStyles":false,"allowEval":false}"#;
                    // For scripts and tests that post a form they did not read from a page.
                    meta name="csrf-token" content=(person.csrf_token.as_str());
                    title { (title) }
                    link rel="stylesheet" href=(style_url());
                    script src=(htmx_url()) defer {}
                }
                body {
                    header.top {
                        a.brand href="/" { "downbeat" }
                        nav data-test="sections" {
                            @for section in Section::ALL {
                                @let here = current == Some(section);
                                a
                                    href=(section.path())
                                    class=[here.then_some("current")]
                                    aria-current=[here.then_some("page")]
                                {
                                    (section.title())
                                }
                            }
                        }
                        span.me data-test="person" {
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
                    main { (body) }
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
