//! The server-rendered console, served by the server on its `DOWNBEAT_LISTEN` address beside the API:
//! every path the API does not route is a console page. It runs only with `DOWNBEAT_CONSOLE_URL`
//! (people sign in with OpenID Connect) or `DOWNBEAT_LOCAL` (one stand-in person, this machine only).
//!
//! Pages live on an authenticated sub-router wrapped by [`session::signed_in`], so sign-in
//! (`/auth/…`) and the assets (`/assets/…`, `/favicon.ico`) stay outside it. The [`security`] layer
//! wraps everything the console answers.
//!
//! A page extracts [`PageCtx`], binds its [`Section`] with [`PageCtx::section`], reads what it
//! shows through [`Page::ops`], and acts as [`Page::session`]'s actor. Each file in `pages/`
//! registers its own handlers (`register`), so the screens grow without touching this file.

mod admission;
mod assets;
mod components;
mod config;
mod filters;
pub(crate) mod forms;
mod held;
mod layout;
mod oidc;
mod page_header;
mod pages;
mod provider_http;
mod refresh;
mod session;
mod sign_in;

use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use maud::Html;

use self::held::Held;
use self::refresh::Refresh;
use crate::access::Action;
use crate::operations::overview::DAYS;
use crate::operations::overview::standing::{self, TaskDays};
use crate::operations::{AdminPermission, Operations, Permit};
use crate::rpc::types::PauseKind;
use crate::zone::IanaZone;
#[cfg(test)]
pub(crate) use admission::Allowlist;
use components::Clock;
pub(crate) use config::{Config, SignIn};
use session::Session;

/// Why the console could not start.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A console setting is refused.
    #[error("{0}")]
    Refused(String),
    /// A secret in the environment is missing or unusable. Never holds the secret's value.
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
pub(crate) enum SignInMode {
    /// `DOWNBEAT_LOCAL`: no sign-in; one stand-in person (loopback host guard lives on the server).
    Local {
        /// The stand-in person's CSRF token, new at every start.
        csrf_token: String,
    },
    /// `DOWNBEAT_CONSOLE_URL`: people sign in through the identity provider.
    SignIn(Box<oidc::Provider>),
}

/// What every console request shares, in axum's router state.
#[derive(Debug)]
pub(crate) struct Console {
    pub(crate) operations: Operations,
    /// The definition's zone: the console shows every time in it.
    pub(crate) zone: IanaZone,
    pub(crate) sign_in: SignInMode,
    pub(crate) authority: Arc<crate::access::Authority>,
    /// Every task's recent days, for the charts.
    pub(crate) task_days: Held<TaskDays>,
}

/// The console with these settings, or for `DOWNBEAT_LOCAL` when `None`: discovers the identity
/// provider, and returns the console as an axum [`Router`] to merge.
pub(crate) async fn service(
    config: Option<Config>,
    operations: Operations,
    zone: IanaZone,
    authority: Arc<crate::access::Authority>,
) -> Result<Router, Error> {
    let sign_in = match config {
        Some(config) => SignInMode::SignIn(Box::new(oidc::Provider::discover(config).await?)),
        None => SignInMode::Local { csrf_token: session::random_token() },
    };
    Ok(router(Arc::new(Console { operations, zone, sign_in, authority, task_days: Held::default() })))
}

fn router(state: Arc<Console>) -> Router {
    let authenticated = pages::register(Router::new(), state.authority.is_database())
        .fallback(layout::not_found)
        .method_not_allowed_fallback(layout::opened_by_address)
        .layer(middleware::from_fn_with_state(Arc::clone(&state), session::signed_in));
    Router::new()
        .route("/assets/style.css", get(assets::style))
        .route("/assets/live.js", get(assets::live))
        .route("/assets/keys.js", get(assets::keys))
        .route("/assets/filters.js", get(assets::filters))
        .route("/assets/favicon.svg", get(assets::favicon))
        .route("/favicon.ico", get(assets::default_favicon))
        .route("/auth/sign-in", get(sign_in::sign_in_page))
        .route("/auth/start", get(sign_in::login))
        .route("/auth/callback", get(sign_in::callback))
        .route("/auth/sign-out", post(sign_in::logout))
        .route("/auth/signed-out", get(sign_in::signed_out))
        .merge(authenticated)
        .layer(middleware::from_fn(security))
        .with_state(state)
}

/// What the console allows a page to do and load, and nothing from elsewhere.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
     form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Wraps every request the console answers: adds console-specific security headers (the listener
/// layer in `server/http.rs` adds `X-Content-Type-Options: nosniff` and default
/// `Cache-Control: no-store` across all routes).
///
/// The answer to a form is `private, no-cache` instead: a browser never posts a form again by itself,
/// so without a copy of its own, going back to a preview or a refused form shows an error page.
async fn security(request: Request, next: Next) -> Response {
    let posted = request.method() == Method::POST;
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if posted {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    }
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CONTENT_SECURITY_POLICY));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    response
}

/// Request context extracted by every authenticated console handler.
#[derive(Debug, Clone)]
pub(crate) struct PageCtx {
    pub(crate) console: Arc<Console>,
    pub(crate) session: Session,
    pub(crate) address: String,
    pub(crate) partial: bool,
    /// How often the reader's pages refresh themselves.
    pub(crate) refresh: Refresh,
}

impl PageCtx {
    /// Binds this request to a sidebar [`Section`].
    pub(crate) fn section(self, section: Section) -> Page {
        Page { ctx: self, section, title: None }
    }
}

impl FromRequestParts<Arc<Console>> for PageCtx {
    type Rejection = StatusCode;

    fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<Console>,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        let result =
            parts.extensions.get::<Session>().cloned().ok_or(StatusCode::INTERNAL_SERVER_ERROR).map(|session| {
                let address =
                    parts.uri.path_and_query().map_or_else(|| "/".to_owned(), |path| path.as_str().to_owned());
                let partial = session::is_partial(&parts.headers);
                let refresh = Refresh::chosen(&parts.headers);
                PageCtx { console: Arc::clone(state), session, address, partial, refresh }
            });
        std::future::ready(result)
    }
}

/// A console handler's page context, bound to a [`Section`].
#[derive(Debug, Clone)]
pub(crate) struct Page {
    ctx: PageCtx,
    section: Section,
    /// What the browser tab names the page; its section when `None`.
    title: Option<String>,
}

/// The return type of every console page handler.
pub(crate) type PageResult = Result<Response, PageError>;

impl Page {
    /// The page with `title` on its browser tab, for a page about one thing of its section.
    pub(crate) fn titled(&self, title: impl Into<String>) -> Page {
        Page { title: Some(title.into()), ..self.clone() }
    }

    pub(crate) fn ops(&self) -> &Operations {
        &self.ctx.console.operations
    }

    pub(crate) fn zone(&self) -> &IanaZone {
        &self.ctx.console.zone
    }

    /// Every task's recent days, up to a minute old.
    pub(crate) async fn task_days(&self) -> Result<Arc<TaskDays>, PageError> {
        let read = async || {
            let tasks: Vec<&str> = self.ops().registry().tasks.keys().copied().collect();
            standing::task_days(self.ops(), &tasks, DAYS).await
        };
        self.ctx.console.task_days.get(read).await.map_err(|error| self.err(error))
    }

    pub(crate) fn clock(&self) -> Clock<'_> {
        Clock::new(&self.ctx.console.zone)
    }

    pub(crate) fn session(&self) -> &Session {
        &self.ctx.session
    }

    pub(crate) fn permit(&self) -> &Permit {
        self.ctx.session.permit()
    }

    pub(crate) fn require_any(&self, action: Action) -> Result<(), PageError> {
        self.permit().require_any(action).map_err(|error| self.err(error))
    }

    pub(crate) fn require_on_task(&self, action: Action, task: &str) -> Result<(), PageError> {
        self.permit().allowed_on_task(self.ops().registry(), action, task).map(|_| ()).map_err(|error| self.err(error))
    }

    pub(crate) fn require_on_schedule(&self, action: Action, schedule: &str) -> Result<(), PageError> {
        self.permit()
            .allowed_on_schedule(self.ops().registry(), action, schedule)
            .map(|_| ())
            .map_err(|error| self.err(error))
    }

    pub(crate) fn require_on_pause(&self, action: Action, kind: PauseKind, name: &str) -> Result<(), PageError> {
        self.permit()
            .allowed_on_pause(self.ops().registry(), action, kind, name)
            .map(|_| ())
            .map_err(|error| self.err(error))
    }

    /// Fails with `404 Not Found` unless the server is running with `DOWNBEAT_DATABASE_ROLES=true`.
    pub(crate) fn require_database_roles(&self) -> Result<(), PageError> {
        if self.ctx.console.authority.is_database() { Ok(()) } else { Err(self.error(PageErrorKind::NotFound)) }
    }

    /// Requires `DOWNBEAT_DATABASE_ROLES=true` (else `404`) and live `admin` access (else `403`).
    pub(crate) fn require_admin(&self) -> Result<AdminPermission, PageError> {
        self.require_database_roles()?;
        self.permit().allowed_manage_access(self.session().groups()).map_err(|error| self.err(error))
    }

    /// The console's OIDC sign-in settings, or `None` in `DOWNBEAT_LOCAL` mode.
    pub(crate) fn sign_in_config(&self) -> Option<&config::SignIn> {
        match &self.ctx.console.sign_in {
            SignInMode::SignIn(provider) => Some(&provider.config().sign_in),
            SignInMode::Local { .. } => None,
        }
    }

    pub(crate) fn address(&self) -> &str {
        &self.ctx.address
    }

    /// Renders `body` inside the console's shell with `200 OK`.
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn ok(&self, body: Html) -> PageResult {
        Ok(self.render(StatusCode::OK, body))
    }

    /// Renders `body` directly into a [`Response`] inside the console's shell.
    pub(crate) fn render(&self, status: StatusCode, body: Html) -> Response {
        let title = self.title.as_deref().unwrap_or_else(|| self.section.title());
        layout::shell(&self.ctx, Some(self.section), title, status, body)
    }

    fn error(&self, kind: PageErrorKind) -> PageError {
        PageError(Box::new(PageErrorInner { ctx: self.ctx.clone(), section: self.section, kind }))
    }

    /// Turns an operation error into a [`PageError`] rendered inside this page's shell.
    pub(crate) fn err(&self, error: crate::operations::Error) -> PageError {
        self.error(PageErrorKind::Operation(error))
    }

    /// Parses a typed path parameter (`Uuid`, `i64`, etc.), returning `404` on parse failure.
    pub(crate) fn parse_path<T: std::str::FromStr>(&self, raw: &str) -> Result<T, PageError> {
        raw.parse::<T>().map_err(|_| self.error(PageErrorKind::NotFound))
    }

    /// Unwraps an axum `Query<T>` extraction, returning `400` inside the shell on parse failure.
    pub(crate) fn query<T>(
        &self,
        query: Result<axum::extract::Query<T>, axum::extract::rejection::QueryRejection>,
    ) -> Result<T, PageError> {
        query
            .map(|axum::extract::Query(value)| value)
            .map_err(|error| self.error(PageErrorKind::BadRequest(error.body_text())))
    }

    /// A `303 See Other` redirect to `location`.
    pub(crate) fn see_other(location: &str) -> Response {
        Redirect::to(location).into_response()
    }
}

/// An error returned from a console page handler, rendered inside [`layout::shell`].
#[derive(Debug)]
pub(crate) struct PageError(Box<PageErrorInner>);

#[derive(Debug)]
struct PageErrorInner {
    ctx: PageCtx,
    section: Section,
    kind: PageErrorKind,
}

#[derive(Debug)]
pub(crate) enum PageErrorKind {
    NotFound,
    OpenedByAddress,
    BadRequest(String),
    Operation(crate::operations::Error),
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        layout::error_page(&self.0.ctx, Some(self.0.section), &self.0.kind)
    }
}

/// One of the console's sections: what the sidebar marks and the page title names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Overview,
    Tasks,
    Runs,
    Pipelines,
    Queues,
    Calendar,
    Access,
    Audit,
}

impl Section {
    /// The sidebar's groups after the overview, each with its sections from A to Z: what is happening,
    /// what the product defines, and what happened.
    pub(crate) const GROUPS: [(&str, &[Section]); 3] = [
        ("Activity", &[Section::Calendar, Section::Queues, Section::Runs]),
        ("Definitions", &[Section::Pipelines, Section::Tasks]),
        ("Records", &[Section::Access, Section::Audit]),
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Tasks => "Tasks",
            Section::Runs => "Runs",
            Section::Pipelines => "Pipelines",
            Section::Queues => "Queues",
            Section::Calendar => "Calendar",
            Section::Access => "Access",
            Section::Audit => "Audit",
        }
    }

    /// The key that goes to the section after `g`, as in GitHub and Linear (`keys.js`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Section::Overview => "o",
            Section::Tasks => "t",
            Section::Runs => "r",
            Section::Pipelines => "p",
            Section::Queues => "q",
            Section::Calendar => "c",
            Section::Access => "x",
            Section::Audit => "a",
        }
    }

    /// The section's own page.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Section::Overview => "/",
            Section::Tasks => "/tasks",
            Section::Runs => "/runs",
            Section::Pipelines => "/pipelines",
            Section::Queues => "/queues",
            Section::Calendar => "/calendar",
            Section::Access => "/access",
            Section::Audit => "/audit",
        }
    }
}
