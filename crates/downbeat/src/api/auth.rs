//! Verifying every request: the token's signature against the issuing caller's keys, its audience,
//! its lifetime, the request it was made for, that a changing request's token is used once, and
//! that the caller is within what this scheduler grants it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State as Extract};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use downbeat_api::types::ErrorCode;
use downbeat_api::{API_VERSION, RequestBinding, Scope, VERSION_HEADER, verify as verify_token};

use super::State;
use super::error::Failure;
use crate::events::Event;
use crate::store::audit;

/// The largest request body the API reads.
const MAX_BODY: usize = 256 * 1024;
/// Requests per second an actor may make, on average, and in a burst.
const RATE: f64 = 20.0;
const BURST: f64 = 100.0;

/// Who is asking, as verified from the token.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    /// The trusted caller that signed the token.
    pub(crate) name: String,
    /// The person or service acting.
    pub(crate) actor: String,
    pub(crate) scope: Scope,
}

impl Caller {
    /// Refuses unless the token's scope covers this.
    pub(crate) fn require(&self, scope: Scope) -> Result<(), Failure> {
        if self.scope >= scope {
            Ok(())
        } else {
            Err(Failure::forbidden(format!("this needs the {scope} scope; the token has {}", self.scope)))
        }
    }

    /// How the audit names who did something: the actor, and the caller that vouched for them.
    pub(crate) fn audit_name(&self) -> String {
        if self.actor == self.name { self.actor.clone() } else { format!("{} (via {})", self.actor, self.name) }
    }
}

/// Every response says which API version the scheduler speaks.
pub(crate) async fn version_header(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(VERSION_HEADER, HeaderValue::from(API_VERSION));
    response
}

pub(crate) async fn verify(Extract(state): Extract<State>, request: Request, next: Next) -> Response {
    match check(&state, request).await {
        Ok(request) => next.run(request).await,
        Err((failure, caller)) => {
            // A database that cannot be reached or fails is not a refused request (spec 14.12).
            if !failure.status().is_server_error() {
                refused(&state, caller, &failure).await;
            }
            failure.into_response()
        }
    }
}

async fn check(state: &State, request: Request) -> Result<Request, (Failure, Option<String>)> {
    let unauthorized =
        |message: String| (Failure::new(StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized, message), None);
    let (parts, body) = request.into_parts();
    let token = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| {
            unauthorized("every request needs `Authorization: Bearer <token>` signed by a trusted caller".into())
        })?
        .to_owned();
    let body: Bytes = axum::body::to_bytes(body, MAX_BODY).await.map_err(|_| {
        (Failure::new(StatusCode::PAYLOAD_TOO_LARGE, ErrorCode::TooLarge, "the request body is over 256 KiB"), None)
    })?;
    // Nested under /v1, the router sees the path without its prefix; the token binds the full one.
    let path_and_query = parts.extensions.get::<axum::extract::OriginalUri>().map_or_else(
        || parts.uri.path_and_query().map_or_default(ToString::to_string),
        |original| original.0.path_and_query().map_or_default(ToString::to_string),
    );
    let binding = RequestBinding { method: parts.method.as_str(), path_and_query: &path_and_query, body: &body };
    let now = chrono::Utc::now().timestamp();
    let config = &state.config;
    let claims = verify_token(
        &token,
        |issuer| config.callers.get(issuer).map(|caller| caller.keys.as_slice()),
        &config.audience,
        binding,
        now,
    )
    .map_err(|error| unauthorized(error.to_string()))?;
    let trusted = &config.callers[&claims.iss];
    let refuse = |message: String| (Failure::forbidden(message), Some(claims.iss.clone()));
    if claims.sub != claims.iss && !trusted.acts_for_people {
        return Err(refuse(format!(
            "caller {} may only act as itself; its tokens must name it as the actor",
            claims.iss
        )));
    }
    if claims.scope > trusted.max_scope {
        return Err(refuse(format!(
            "caller {} may be granted at most {}; the token asks for {}",
            claims.iss, trusted.max_scope, claims.scope
        )));
    }
    if !state.rate_limits.allow(&format!("{}/{}", claims.iss, claims.sub)) {
        return Err((
            Failure::new(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::RateLimited,
                "too many requests from this actor; slow down",
            ),
            Some(claims.iss.clone()),
        ));
    }
    if parts.method != Method::GET {
        let first_use: bool = sqlx::query_scalar(
            "INSERT INTO downbeat.used_token (caller, jti, expires_at) VALUES ($1, $2, to_timestamp($3::bigint + $4::bigint + 1))
             ON CONFLICT DO NOTHING RETURNING true",
        )
        .bind(&claims.iss)
        .bind(&claims.jti)
        .bind(claims.exp)
        .bind(downbeat_api::LEEWAY_SECONDS)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| (Failure::from(error), None))?
        .unwrap_or(false);
        if !first_use {
            // The token verified, so its caller is known and is named in the report.
            let message = "this token has been used already; sign a new one for each request";
            return Err((
                Failure::new(StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized, message),
                Some(claims.iss.clone()),
            ));
        }
    }
    let caller = Caller { name: claims.iss, actor: claims.sub, scope: claims.scope };
    let mut request = Request::from_parts(parts, Body::from(body));
    request.extensions_mut().insert(caller);
    Ok(request)
}

/// How often, at most, `on_event` hears about the refusals of one caller and status.
pub(crate) const REPORT_REFUSALS_EVERY: Duration = Duration::from_secs(60);

/// Refused requests are counted and reported, since a burst of them is worth knowing about.
///
/// Each is logged; `on_event` hears at most once a minute per caller and status, with how many
/// there were, so a flood of bad requests cannot flood the database. The first is reported at once;
/// those counted after it are reported by [`report_due`] once the minute is up, even when no other
/// refusal follows.
async fn refused(state: &State, caller: Option<String>, failure: &Failure) {
    tracing::warn!(?caller, ?failure, "a control API request was refused");
    let status = failure.status().as_u16();
    let Some(count) = state.refusals.count((caller.clone(), status), failure.message(), Instant::now()) else {
        return;
    };
    if let Err(error) = report(state, caller.clone(), status, count, failure.message()).await {
        tracing::warn!(%error, ?caller, status, count, "the refused requests could not be recorded for on_event");
    }
}

/// Reports the refusals counted since each caller and status was last reported, once its minute
/// is up. A report that cannot be recorded is logged, and the others still go ahead.
pub(crate) async fn report_due(state: &State) -> Result<(), std::convert::Infallible> {
    for ((caller, status), count, reason) in state.refusals.due(Instant::now()) {
        if let Err(error) = report(state, caller.clone(), status, count, &reason).await {
            tracing::warn!(%error, ?caller, status, count, "the refused requests could not be recorded for on_event");
        }
    }
    Ok(())
}

async fn report(state: &State, caller: Option<String>, status: u16, count: i64, reason: &str) -> sqlx::Result<()> {
    let mut connection = state.pool.acquire().await?;
    let event = Event::RequestRefused { caller, status, count, reason: reason.to_owned() };
    audit::event(&mut connection, &event, None, None, None).await
}

/// Who was refused (the caller, if the token named a trusted one) and with which status.
type RefusalKey = (Option<String>, u16);

/// The refusals of one caller and status not yet reported, the latest one's reason, and when they
/// were last reported.
#[derive(Debug)]
struct Pending {
    count: i64,
    reason: String,
    reported: Option<Instant>,
}

/// Refused requests per caller and status since each was last reported, and when that was.
#[derive(Debug, Default)]
pub(crate) struct Refusals(Mutex<HashMap<RefusalKey, Pending>>);

impl Refusals {
    /// Counts one refusal; returns how many to report when a minute has passed since the last
    /// report (or for the first).
    fn count(&self, key: RefusalKey, reason: &str, now: Instant) -> Option<i64> {
        let mut counts = self.0.lock().expect("refusal counts");
        let pending = counts.entry(key).or_insert_with(|| Pending { count: 0, reason: String::new(), reported: None });
        pending.count += 1;
        reason.clone_into(&mut pending.reason);
        if pending.reported.is_some_and(|at| now.duration_since(at) < REPORT_REFUSALS_EVERY) {
            return None;
        }
        let total = pending.count;
        pending.count = 0;
        pending.reported = Some(now);
        Some(total)
    }

    /// Takes the counts whose minute is up, with their latest reason. A caller and status with
    /// nothing left to report is forgotten once its minute is up, so the map stays small.
    fn due(&self, now: Instant) -> Vec<(RefusalKey, i64, String)> {
        let mut counts = self.0.lock().expect("refusal counts");
        let mut due = Vec::new();
        counts.retain(|key, pending| {
            if pending.reported.is_some_and(|at| now.duration_since(at) < REPORT_REFUSALS_EVERY) {
                return true;
            }
            if pending.count == 0 {
                return false;
            }
            due.push((key.clone(), pending.count, pending.reason.clone()));
            pending.count = 0;
            pending.reported = Some(now);
            true
        });
        due
    }
}

/// A token bucket per actor.
#[derive(Debug, Default)]
pub(crate) struct RateLimits(Mutex<HashMap<String, (f64, Instant)>>);

impl RateLimits {
    fn allow(&self, actor: &str) -> bool {
        let mut buckets = self.0.lock().expect("rate limits");
        let now = Instant::now();
        let (tokens, last) = buckets.entry(actor.to_owned()).or_insert((BURST, now));
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * RATE).min(BURST);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_reported_at_once_and_its_rest_when_the_minute_is_up() {
        let refusals = Refusals::default();
        let start = Instant::now();
        let key = || (None, 401);
        assert_eq!(refusals.count(key(), "bad token", start), Some(1), "the first is reported at once");
        for _ in 0..99 {
            assert_eq!(refusals.count(key(), "bad token", start), None);
        }
        assert!(refusals.due(start + Duration::from_secs(30)).is_empty(), "not within the minute");

        let due = refusals.due(start + Duration::from_secs(61));
        assert_eq!(due, [(key(), 99, "bad token".to_owned())], "the other 99, with no refusal after them");
        assert!(refusals.due(start + Duration::from_secs(200)).is_empty(), "each refusal is reported once");
        assert_eq!(refusals.count(key(), "bad token", start + Duration::from_secs(201)), Some(1), "then at once again");
    }
}
