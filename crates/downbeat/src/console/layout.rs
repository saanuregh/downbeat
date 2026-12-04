//! The frame around every console page: the document head, the top bar with the sections and the
//! signed-in person, and the error and not-found pages.
//!
//! A request from htmx (`HX-Request`), which only a live section's refresh sends, is answered
//! with the page alone, without the frame: the section picks its own new copy out of it
//! (`hx-select`, see [`components::live`](super::components::live)).

use topcoat::context::{Cx, try_context};
use topcoat::htmx::hx_request;
use topcoat::router::error::NotFoundError;
use topcoat::router::header::{self, HeaderValue};
use topcoat::router::{Slot, StatusCode, layout, not_found};
use topcoat::view::{View, class, error_boundary, view};

use super::assets::{htmx_url, style_url};
use super::components::{csrf_field, failure};
use super::{Section, session};
use crate::operations::Error;

#[layout("/(console)")]
pub(super) async fn shell(cx: &Cx, slot: Slot<'_>) -> topcoat::Result<impl View> {
    let current = try_context::<Section>(cx).copied();
    let title = current.map_or_else(|| "downbeat".to_owned(), |section| format!("{} · downbeat", section.title()));
    let person = session::current(cx);
    let no_store = (header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let body = view! {
        error_boundary(
            fallback: |error| {
                let (status, heading, message) = if error.downcast_ref::<NotFoundError>().is_some() {
                    (StatusCode::NOT_FOUND, "Page not found", "There is no page at this address.".to_owned())
                } else if let Some(error) = error.downcast_ref::<Error>() {
                    failure(error)
                } else {
                    return Err(error);
                };
                Ok(view! {
                    (status)
                    <h1 data-test="heading">(heading)</h1>
                    <p class="panel" data-test="error">(message)</p>
                    <p><a href="/">"Back to the overview"</a></p>
                })
            },
            (slot)
        )
    };
    Ok(view! {
        (no_store)
        if hx_request(cx) {
            (body)
        } else {
            <!DOCTYPE html>
            <html lang="en">
                <head>
                    <meta charset="utf-8">
                    <meta name="viewport" content="width=device-width, initial-scale=1">
                    // No inline styles or `eval`: the console's CSP allows neither.
                    <meta name="htmx-config" content=r#"{"includeIndicatorStyles":false,"allowEval":false}"#>
                    // For scripts and tests that post a form they did not read from a page.
                    <meta name="csrf-token" content=(person.csrf_token.as_str())>
                    <title>(title)</title>
                    <link rel="stylesheet" href=(style_url())>
                    <script src=(htmx_url()) defer=(true)></script>
                </head>
                <body>
                    <header class="top">
                        <a class="brand" href="/">"downbeat"</a>
                        <nav data-test="sections">
                            for section in Section::ALL {
                                let here = current == Some(section);
                                <a
                                    href=(section.path())
                                    class=(class!("current" if here))
                                    if here { aria-current="page" }
                                >
                                    (section.title())
                                </a>
                            }
                        </nav>
                        <span class="me" data-test="person">
                            (person.email.as_str())
                            if person.signed_in {
                                " · "
                                <form class="inline" method="post" action="/auth/sign-out">
                                    csrf_field()
                                    <button class="link" data-test="sign-out">"Sign out"</button>
                                </form>
                            } else {
                                " · local mode"
                            }
                        </span>
                    </header>
                    <main>(body)</main>
                </body>
            </html>
        }
    })
}

// Every address no page serves is answered with the not-found page, inside the frame.
not_found!("/(console)");
