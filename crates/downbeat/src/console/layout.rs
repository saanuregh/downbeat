//! The frame around every console page: the document head, the sidebar with the search, the
//! sections and the signed-in person, which a phone has behind a button, and the error and not-found pages.
//!
//! A live-section refresh (`X-Downbeat-Partial: 1`) is answered with the page alone, without the
//! frame: `live.js` picks its section's new copy out of it by `id` (see
//! [`components::live`](super::components::live)).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{DOCTYPE, Html, html};

use super::assets::{favicon_url, filters_url, keys_url, live_url, style_url};
use super::components::{LOGO, csrf_field, failure, path_segment};
use super::{PageCtx, PageErrorKind, Section};
use crate::access::{Access, AccessArea};

/// Wraps `body` in the console's document shell (or returns `body` alone for a live refresh) with
/// `status`; `title` names the browser tab.
pub(super) fn shell(ctx: &PageCtx, current: Option<Section>, title: &str, status: StatusCode, body: Html) -> Response {
    let markup = if ctx.partial {
        body
    } else {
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
                    title { (title) " · downbeat" }
                    link rel="icon" type="image/svg+xml" href=(favicon_url());
                    link rel="stylesheet" href=(style_url());
                    script src=(live_url()) defer {}
                    script src=(keys_url()) defer {}
                    script src=(filters_url()) defer {}
                }
                body.app {
                    aside.sidebar {
                        a.brand href="/" { (LOGO) "downbeat" }
                        // Without the keyboard script, the task list is the way to find a task.
                        a.search href="/tasks" data-palette {
                            span { "Search" }
                            kbd { "Ctrl K" }
                        }
                        // Only a narrow screen has the button: a wide one always shows what it opens.
                        button.menu type="button" popovertarget="menu" { "Menu" }
                        div id="menu" popover {
                            nav data-test="sections" aria-label="Sections" {
                                (section_link(Section::Overview, current))
                                @for (group, sections) in Section::GROUPS {
                                    div.group role="group" aria-label=(group) {
                                        div.group-name aria-hidden="true" { (group) }
                                        @for section in sections {
                                            @if *section != Section::Access || ctx.console.authority.is_database() {
                                                (section_link(*section, current))
                                            }
                                        }
                                    }
                                }
                            }
                            (ctx.refresh.control(&ctx.console.zone))
                            div.me {
                                span data-test="person" {
                                    (person.email.as_str())
                                    @if ctx.console.authority.enforces_access() {
                                        " · "
                                        @let access_summary = person.access().to_string();
                                        span.role-chip data-test="role" tabindex="0" data-tip=(access_summary) title=(access_summary) {
                                            (role_label(person.access()))
                                        }
                                    }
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

/// A section's link in the sidebar, marked when it is the `current` one.
fn section_link(section: Section, current: Option<Section>) -> Html {
    let here = current == Some(section);
    html! {
        a
            href=(section.path())
            class=[here.then_some("current")]
            aria-current=[here.then_some("page")]
            data-key=(section.key())
        {
            (section.title())
        }
    }
}

/// Renders an error page inside [`shell`].
pub(super) fn error_page(ctx: &PageCtx, current: Option<Section>, kind: &PageErrorKind) -> Response {
    let (status, heading, message) = match kind {
        PageErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "Page not found", "There is no page at this address.".to_owned())
        }
        PageErrorKind::OpenedByAddress => (
            StatusCode::METHOD_NOT_ALLOWED,
            "Nothing to open here",
            "This address works only from its button. Go to the page with the button, such as the run's or the \
             task's, and press it there."
                .to_owned(),
        ),
        PageErrorKind::BadRequest(message) => (StatusCode::BAD_REQUEST, "Not possible", message.clone()),
        PageErrorKind::Operation(error) => failure(error),
    };
    let body = html! {
        h1 data-test="heading" { (heading) }
        p.panel data-test="error" { (message) }
        p { a href="/" { "Back to the overview" } }
    };
    shell(ctx, current, heading, status, body)
}

/// Every address no page serves is answered with the not-found page, inside the frame.
pub(super) async fn not_found(ctx: PageCtx) -> Response {
    error_page(&ctx, None, &PageErrorKind::NotFound)
}

/// Every address that takes only an action's form is answered with a page saying so when it is opened by
/// itself, as from the address bar or a copied link.
pub(super) async fn opened_by_address(ctx: PageCtx) -> Response {
    error_page(&ctx, None, &PageErrorKind::OpenedByAddress)
}

/// Concise sidebar badge derived from a caller's [`Access`]; the full description sits on `title`.
fn role_label(access: &Access) -> String {
    if access.can_manage_access() {
        return "admin".to_owned();
    }
    if access.is_full_operator() {
        return "operator".to_owned();
    }
    if access.is_plain_viewer() {
        return "viewer".to_owned();
    }
    let areas: Vec<&str> = access.areas().map(AccessArea::name).collect();
    match areas.as_slice() {
        [] => "limited".to_owned(),
        [one] => format!("limited: {one}"),
        [first, second] => format!("limited: {first}, {second}"),
        [first, second, rest @ ..] => format!("limited: {first}, {second} +{}", rest.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::role_label;
    use crate::access::{Access, AccessArea, Action};

    const ALPHA: AccessArea = AccessArea::named("alpha");
    const BETA: AccessArea = AccessArea::named("beta");
    const GAMMA: AccessArea = AccessArea::named("gamma");
    const DELTA: AccessArea = AccessArea::named("delta");

    #[test]
    fn role_label_covers_operator_viewer_and_limited_shapes() {
        assert_eq!(role_label(&Access::admin()), "admin");
        assert_eq!(role_label(&Access::operator()), "operator");
        assert_eq!(role_label(&Access::viewer()), "viewer");
        assert_eq!(role_label(&Access::viewer().allow_everywhere(Action::Start)), "limited");
        assert_eq!(role_label(&Access::viewer().allow_pause_queue(crate::Queue::named("heavy"))), "limited");
        assert_eq!(role_label(&Access::viewer().allow_in(ALPHA, Action::Start)), "limited: alpha");
        assert_eq!(
            role_label(&Access::viewer().allow_in(BETA, Action::Start).allow_in(ALPHA, Action::Retry)),
            "limited: alpha, beta"
        );
        assert_eq!(
            role_label(
                &Access::viewer()
                    .allow_in(ALPHA, Action::Start)
                    .allow_in(BETA, Action::Retry)
                    .allow_in(GAMMA, Action::Pause)
            ),
            "limited: alpha, beta +1"
        );
        assert_eq!(
            role_label(
                &Access::viewer()
                    .allow_in(ALPHA, Action::Start)
                    .allow_in(BETA, Action::Retry)
                    .allow_in(GAMMA, Action::Pause)
                    .allow_in(DELTA, Action::Resume)
            ),
            "limited: alpha, beta +2"
        );
    }
}
