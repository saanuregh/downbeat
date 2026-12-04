//! The server-rendered console, served by the scheduler on its `--listen` address beside the API:
//! every path the API does not route is a console page. It runs only with `--console <file>`
//! (people sign in with OpenID Connect) or `--local` (one stand-in person, this machine only).
//!
//! Pages live under the route group `/(console)`, which the served URLs do not show: the
//! [`session::signed_in`] layer wraps exactly them, so sign-in (`/auth/…`) and the assets
//! (`/assets/…`) stay outside it. The [`security`] layer wraps everything the console answers.
//!
//! A page reads what it shows through [`operations`](crate::operations) with [`operations`], and
//! the signed-in person with [`session::current`]. Each file in `pages/` registers its own handlers
//! (`register`), so the screens grow without touching this file.

mod assets;
mod components;
mod config;
mod forms;
mod layout;
mod pages;
mod session;
mod sign_in;

use std::path::{Path, PathBuf};

use chrono_tz::Tz;
use topcoat::context::{Cx, context};
use topcoat::cookie::CookieLayer;
use topcoat::router::header::{self, HeaderValue};
use topcoat::router::response::{IntoResponse, Response};
use topcoat::router::tower::TowerService;
use topcoat::router::{Body, Next, Router, StatusCode, layer};

use crate::operations::Operations;
pub(crate) use config::Config;

/// Why the console could not start.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("reading {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}: {source}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("{}: {message}", path.display())]
    Refused { path: PathBuf, message: String },
    /// A secret the console file names in the environment is missing or unusable. Never holds the
    /// secret's value.
    #[error("{variable} {problem}")]
    Secret { variable: String, problem: String },
    #[error("discovering the identity provider {issuer}: {source}")]
    Discovery {
        issuer: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// How people reach the console.
#[derive(Debug)]
pub(crate) enum Access {
    /// `--local`: no sign-in; one stand-in person, and requests only to this machine's own names
    /// on this port.
    Local {
        port: u16,
        /// The stand-in person's CSRF token, new at every start.
        csrf_token: String,
    },
    /// `--console <file>`: people sign in through the identity provider.
    SignIn(Box<sign_in::Provider>),
}

/// What every console request shares, in the router's context.
#[derive(Debug)]
pub(crate) struct Console {
    operations: Operations,
    /// The definition's zone: the console shows every time in it.
    zone: Tz,
    access: Access,
}

/// The console for `--console <file>`, or for `--local` listening on `port`: reads the file,
/// discovers the identity provider, and returns the console as a service to mount.
pub(crate) async fn service(
    file: Option<&Path>,
    port: u16,
    operations: Operations,
    zone: Tz,
) -> Result<TowerService, Error> {
    let (access, key) = match file {
        Some(path) => {
            let config = Config::from_file(path)?;
            let key = config.cookie_key()?;
            (Access::SignIn(Box::new(sign_in::Provider::discover(config).await?)), key)
        }
        None => (Access::Local { port, csrf_token: session::random_token() }, cookie::Key::generate()),
    };
    Ok(TowerService::new(router(Console { operations, zone, access }, key)))
}

fn router(console: Console, key: cookie::Key) -> Router {
    let router = Router::builder()
        .with(console)
        .with(key)
        .layer(security)
        .layer(CookieLayer::new())
        .layout(layout::shell)
        .layer(session::signed_in)
        .page(layout::not_found)
        .route(assets::style)
        .route(assets::htmx)
        .route(sign_in::login)
        .route(sign_in::callback)
        .route(sign_in::logout)
        .route(sign_in::signed_out);
    pages::register(router).build()
}

/// The scheduler's operations, for a page to read and act through.
pub(crate) fn operations(cx: &Cx) -> &Operations {
    &context::<Console>(cx).operations
}

/// The zone the console shows times in: the definition's.
pub(crate) fn zone(cx: &Cx) -> Tz {
    context::<Console>(cx).zone
}

/// What the console allows a page to do and load, and nothing from elsewhere.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
     form-action 'self'; frame-ancestors 'none'";

/// Wraps every request the console answers: in `--local` mode it refuses names other than this
/// machine's own, then it sets the security headers on the answer.
#[layer("/")]
async fn security(cx: &Cx, body: Body, next: Next<'_>) -> topcoat::Result<Response> {
    if let Access::Local { port, .. } = &context::<Console>(cx).access {
        let host = topcoat::router::request::headers(cx).get(header::HOST).and_then(|value| value.to_str().ok());
        if !host.is_some_and(|host| is_this_machine(host, *port)) {
            return (
                StatusCode::FORBIDDEN,
                "in --local mode the console answers only to 127.0.0.1, localhost or [::1]",
            )
                .into_response(cx);
        }
    }
    let mut response = next.run(cx, body).await?;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CONTENT_SECURITY_POLICY));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    Ok(response)
}

/// Whether `host`, a request's `Host` header, names this machine on `port`. In `--local` mode
/// everyone is the stand-in person, so a page elsewhere must not reach the console by pointing its
/// own name at this machine (DNS rebinding).
fn is_this_machine(host: &str, port: u16) -> bool {
    [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")].iter().any(|ours| ours == host)
}

/// One of the console's sections: what the top bar marks and the page title names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Overview,
    Jobs,
    Runs,
    Pipelines,
    Queues,
    Calendar,
    Report,
    Audit,
}

impl Section {
    /// Every section, in the top bar's order.
    pub(crate) const ALL: [Section; 8] = [
        Section::Overview,
        Section::Jobs,
        Section::Runs,
        Section::Pipelines,
        Section::Queues,
        Section::Calendar,
        Section::Report,
        Section::Audit,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Jobs => "Jobs",
            Section::Runs => "Runs",
            Section::Pipelines => "Pipelines",
            Section::Queues => "Queues",
            Section::Calendar => "Calendar",
            Section::Report => "Report",
            Section::Audit => "Audit",
        }
    }

    /// The section's own page.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Section::Overview => "/",
            Section::Jobs => "/jobs",
            Section::Runs => "/runs",
            Section::Pipelines => "/pipelines",
            Section::Queues => "/queues",
            Section::Calendar => "/calendar",
            Section::Report => "/report",
            Section::Audit => "/audit",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_this_machine;

    #[test]
    fn only_this_machines_own_names_on_its_port_are_answered() {
        for host in ["127.0.0.1:7400", "localhost:7400", "[::1]:7400"] {
            assert!(is_this_machine(host, 7400), "{host}");
        }
        for host in ["attacker.example", "127.0.0.1", "localhost:7401", "[::1]:74000", "localhost:74000", ""] {
            assert!(!is_this_machine(host, 7400), "{host}");
        }
    }
}
