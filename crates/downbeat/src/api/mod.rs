//! The control API: the one HTTP interface on the scheduler. Programs use it to start jobs, and the
//! console uses it for everything people see and do. Every request is verified against a token
//! signed by a trusted caller; the scheduler holds only public keys.
//!
//! The handlers are filed by the resource the router serves them under, each file with its reads
//! and its changes. Every list is bounded and paged in the database. Every change accepts
//! `?preview=true`, which changes nothing and says what the action would do; each real change
//! writes an audit row naming the caller and the actor.

mod audit;
mod auth;
mod backfills;
mod calendar;
mod chains;
mod error;
mod health;
mod jobs;
mod overrides;
mod pauses;
mod pipelines;
mod queues;
mod report;
mod runs;
mod schedules;
mod start;

use crate::process_error::ProcessError;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use downbeat_api::types::{Done, Page, Preview, StartedBy};
use downbeat_api::with_defaults;
use downbeat_api::{DEVELOPMENT_AUDIENCE, PublicKey, Scope, development_key};
use serde::Deserialize;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::registry::{RegisteredJob, Registry};
use crate::schedule::CompiledSchedule;
use crate::store::ending::HistoryRow;
use crate::store::history;
use crate::store::runs::RunRow;
use auth::{Caller, RateLimits};
use error::ApiFailure;

/// The address `--local` listens on when no other is given.
const LOCAL_LISTEN: &str = "127.0.0.1:7400";

/// Who may call this scheduler, and where it listens.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    /// The name tokens must carry in `aud` to be for this scheduler.
    pub(crate) audience: String,
    pub(crate) callers: BTreeMap<String, TrustedCaller>,
}

/// A caller the scheduler trusts, and the most it may be granted.
#[derive(Debug, Clone)]
pub(crate) struct TrustedCaller {
    pub(crate) keys: Vec<PublicKey>,
    pub(crate) max_scope: Scope,
    /// Whether its tokens may name someone else as the actor, as a console does for people.
    pub(crate) acts_for_people: bool,
}

/// The callers file, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CallersFile {
    audience: String,
    #[serde(default, rename = "caller")]
    callers: Vec<CallerEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CallerEntry {
    name: String,
    keys: Vec<String>,
    max_scope: Scope,
    #[serde(default)]
    acts_for_people: bool,
}

impl Config {
    /// The API's configuration from the command line, or `None` when the API is off.
    pub(crate) fn load(
        listen: Option<SocketAddr>,
        callers: Option<&Path>,
        local: bool,
    ) -> Result<Option<Config>, ProcessError> {
        if local {
            let listen = listen.unwrap_or_else(|| LOCAL_LISTEN.parse().expect("a valid address"));
            if !listen.ip().is_loopback() {
                return Err(ProcessError::Refused(format!(
                    "--local listens on this machine only; {listen} is not a loopback address"
                )));
            }
            let caller = TrustedCaller {
                keys: vec![development_key().public()],
                max_scope: Scope::Administer,
                acts_for_people: true,
            };
            return Ok(Some(Config {
                listen,
                audience: DEVELOPMENT_AUDIENCE.to_owned(),
                callers: BTreeMap::from([("local".to_owned(), caller)]),
            }));
        }
        let Some(listen) = listen else { return Ok(None) };
        let path = callers.ok_or_else(|| {
            ProcessError::Refused(
                "--listen needs --callers, the file of trusted callers (or --local to try it out)".to_owned(),
            )
        })?;
        let text = std::fs::read_to_string(path)
            .map_err(|source| ProcessError::io(format!("reading {}", path.display()), source))?;
        let file: CallersFile =
            toml::from_str(&text).map_err(|source| ProcessError::CallersFile { path: path.to_path_buf(), source })?;
        let mut callers = BTreeMap::new();
        for entry in file.callers {
            let keys = entry.keys.iter().map(|key| PublicKey::from_base64(key)).collect::<Result<Vec<_>, _>>()?;
            if keys.is_empty() {
                return Err(ProcessError::Refused(format!("caller {} has no keys", entry.name)));
            }
            let caller = TrustedCaller { keys, max_scope: entry.max_scope, acts_for_people: entry.acts_for_people };
            if callers.insert(entry.name.clone(), caller).is_some() {
                return Err(ProcessError::Refused(format!("caller {} is listed twice", entry.name)));
            }
        }
        Ok(Some(Config { listen, audience: file.audience, callers }))
    }
}

/// What every handler shares.
pub(crate) struct ApiState {
    pub(crate) pool: PgPool,
    pub(crate) registry: Arc<Registry>,
    pub(crate) config: Config,
    rate_limits: RateLimits,
    refusals: auth::Refusals,
}

pub(crate) type State = Arc<ApiState>;

pub(crate) async fn serve(
    pool: PgPool,
    registry: Arc<Registry>,
    config: Config,
    stop: CancellationToken,
) -> Result<(), ProcessError> {
    let listen = config.listen;
    let state = Arc::new(ApiState {
        pool,
        registry,
        config,
        rate_limits: RateLimits::default(),
        refusals: auth::Refusals::default(),
    });
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|source| ProcessError::io(format!("listening on {listen}"), source))?;
    tracing::info!(%listen, "control API listening");
    let reporting = tokio::spawn(crate::periodic::every(
        auth::REPORT_REFUSALS_EVERY,
        stop.clone(),
        "reporting refused requests",
        {
            let state = Arc::clone(&state);
            move || {
                let state = Arc::clone(&state);
                async move { auth::report_due(&state).await }
            }
        },
    ));
    let served = axum::serve(listener, router(state))
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await
        .map_err(|source| ProcessError::io(format!("serving on {listen}"), source));
    reporting.abort();
    served
}

pub(crate) fn router(state: State) -> Router {
    let api = Router::new()
        .route("/jobs", get(jobs::jobs))
        .route("/jobs/{name}", get(jobs::job))
        .route("/jobs/{name}/runs", post(start::start))
        .route("/pipelines", get(pipelines::pipelines))
        .route("/pipelines/{name}", get(pipelines::pipeline))
        .route("/chains/{id}", get(chains::chain))
        .route("/chains/{id}/cancel", post(chains::cancel_chain))
        .route("/runs", get(runs::runs))
        .route("/runs/{id}", get(runs::run))
        .route("/runs/{id}/cancel", post(runs::cancel_run))
        .route("/runs/{id}/retry", post(runs::retry))
        .route("/runs/{id}/mark-succeeded", post(runs::mark_succeeded))
        .route("/runs/{id}/check-now", post(runs::check_now))
        .route("/calendar", get(calendar::calendar))
        .route("/schedules", get(schedules::schedules))
        .route("/schedules/{name}/runs", post(start::start_schedule))
        .route("/queues", get(queues::queues))
        .route("/pauses", get(pauses::pauses))
        .route("/pauses/all", put(pauses::put_pause_of_all).delete(pauses::delete_pause_of_all))
        .route("/pauses/{kind}/{name}", put(pauses::put_pause).delete(pauses::delete_pause))
        .route("/overrides", get(overrides::overrides).post(overrides::add_override))
        .route("/overrides/{id}", delete(overrides::remove_override))
        .route("/backfills", get(backfills::backfills).post(backfills::start_backfill))
        .route("/backfills/{id}/cancel", post(backfills::cancel_backfill))
        .route("/audit", get(audit::audit))
        .route("/report", get(report::report))
        // Unknown paths under /v1 go through the token check too, so a request without one is
        // answered 401 and counted, like any other (spec 14.3).
        .fallback(|| async { error::ApiFailure::not_found("there is no such endpoint; see the HTTP API reference") })
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&state), auth::verify));
    Router::new()
        .nest("/v1", api)
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .route("/version", get(health::version))
        .fallback(|| async { error::ApiFailure::not_found("there is no such endpoint; see the HTTP API reference") })
        .layer(axum::middleware::from_fn(error::as_json))
        .with_state(state)
}

/// The most items one page returns.
const MAX_PAGE: i64 = 200;

/// How many items a page holds: `limit`, or 50, and never more than [`MAX_PAGE`].
fn page_size(limit: Option<i64>) -> i64 {
    limit.unwrap_or(50).clamp(1, MAX_PAGE)
}

/// A page of `items`, which were fetched with one more than `size` so that the extra one says
/// another page follows; the next page then starts after the cursor of this page's last item.
fn page_of<T>(mut items: Vec<T>, size: i64, cursor: impl Fn(&T) -> String) -> Page<T> {
    let size = usize::try_from(size).unwrap_or(0);
    let more = items.len() > size;
    items.truncate(size);
    let next_cursor = if more { items.last().map(cursor) } else { None };
    with_defaults!(Page { items, next_cursor })
}

/// The id a list's cursor holds, for a list ordered by its id.
fn id_cursor(text: &str) -> Result<i64, ApiFailure> {
    text.parse().map_err(|_| ApiFailure::bad_request("the cursor is not one this API returned"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewQuery {
    #[serde(default)]
    preview: bool,
}

type Acted = Result<Response, ApiFailure>;

#[allow(clippy::unnecessary_wraps)] // Each handler ends with one of these; returning `Acted` keeps them uniform.
fn preview(effects: Vec<String>, false_conditions: Vec<String>) -> Acted {
    Ok(Json(with_defaults!(Preview { effects, false_conditions })).into_response())
}

#[allow(clippy::unnecessary_wraps)]
fn done(message: impl Into<String>, run_id: Option<Uuid>, id: Option<i64>) -> Acted {
    Ok(Json(with_defaults!(Done { message: message.into(), run_id, id })).into_response())
}

/// A service acting for itself is a program; anyone a caller vouches for is a person.
fn started_by(caller: &Caller) -> StartedBy {
    if caller.actor == caller.name { StartedBy::Program } else { StartedBy::Person }
}

/// The names of the jobs a job follows, from its link; none without one.
fn parents(job: &RegisteredJob) -> Vec<String> {
    job.link.as_ref().map_or_default(|link| link.parents.iter().map(|parent| (*parent).to_owned()).collect())
}

fn job<'a>(state: &'a State, name: &str) -> Result<&'a RegisteredJob, ApiFailure> {
    state.registry.job(name).ok_or_else(|| ApiFailure::not_found(format!("there is no job named {name}")))
}

fn known_schedule<'a>(state: &'a State, name: &str) -> Result<&'a CompiledSchedule, ApiFailure> {
    state
        .registry
        .schedules
        .get(name)
        .ok_or_else(|| ApiFailure::not_found(format!("there is no schedule named {name}")))
}

/// The run, unfinished or finished.
enum Found {
    Unfinished(RunRow),
    Finished(HistoryRow),
}

async fn find_run(state: &State, id: Uuid) -> Result<Found, ApiFailure> {
    let mut connection = state.pool.acquire().await?;
    if let Some(row) = crate::store::runs::get(&mut connection, id).await? {
        return Ok(Found::Unfinished(row));
    }
    let row = history::get(&mut *connection, id)
        .await?
        .ok_or_else(|| ApiFailure::not_found(format!("there is no run {id}")))?;
    Ok(Found::Finished(row))
}
