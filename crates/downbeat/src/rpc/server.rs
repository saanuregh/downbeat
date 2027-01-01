//! `POST /rpc`: checks the caller's key, reads one JSON-RPC 2.0 request, runs its operation and
//! answers its result or error. Every JSON-RPC answer is HTTP 200, except a missing or unknown key,
//! which is 401 with a JSON-RPC error.

use crate::rpc::types::{ErrorCode, PauseKind};
use crate::store::audit::AuditFilters;
use crate::task::holds_nul;
use axum::Json;
use axum::extract::{Request as HttpRequest, State as Extract};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::postgres::{PgDatabaseError, PgSeverity};

use super::{Code, Method, Previewable, Request, methods};
use crate::access::{Action, Authority, Who};
use crate::operations::{self, Acted, Actor, Mode, Operations, Permit};
use crate::server::http::State;

/// The largest request body the RPC reads.
const MAX_BODY: usize = 256 * 1024;

/// A JSON-RPC error: its code, its sentence and, for an application error, the API's error word.
#[derive(Debug)]
struct Failure {
    code: Code,
    message: String,
    word: Option<ErrorCode>,
}

impl Failure {
    fn new(code: Code, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into(), word: None }
    }

    fn with_word(code: Code, word: ErrorCode, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into(), word: Some(word) }
    }

    /// An application error: code -32000, named by its word.
    fn application(word: ErrorCode, message: impl Into<String>) -> Failure {
        Failure::with_word(Code::Application, word, message)
    }

    fn into_answer(self, id: &Value) -> Value {
        let mut error = json!({ "code": self.code.number(), "message": self.message });
        if let Some(word) = self.word {
            error["data"] = json!({ "code": word });
        }
        json!({ "jsonrpc": "2.0", "id": id, "error": error })
    }
}

pub(crate) async fn handle(Extract(state): Extract<State>, request: HttpRequest) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts.headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()).and_then(bearer_key);
    let caller = match key {
        None => Err("every call needs `Authorization: Bearer <key>`, with a key DOWNBEAT_API_KEYS lists"),
        Some(key) => state.api_keys.named_by_key(key).ok_or("the key is not one DOWNBEAT_API_KEYS lists"),
    };
    let caller = match caller {
        Ok(caller) => caller.to_owned(),
        Err(message) => {
            tracing::warn!(reason = message, "an RPC call was refused");
            let failure = Failure::application(ErrorCode::Unauthenticated, message);
            return (StatusCode::UNAUTHORIZED, Json(failure.into_answer(&Value::Null))).into_response();
        }
    };
    let declared_too_large = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|length| length > MAX_BODY);
    if declared_too_large {
        return Json(too_large()).into_response();
    }
    let answer = match read_body(body).await {
        Ok(body) => answer(&state.operations, &state.authority, caller, &body).await,
        Err(BodyError::TooLarge) => too_large(),
        Err(BodyError::Read(error)) => {
            tracing::warn!(%error, "an RPC call's body could not be read");
            Failure::new(Code::InvalidRequest, "the request body could not be read whole").into_answer(&Value::Null)
        }
    };
    Json(answer).into_response()
}

enum BodyError {
    TooLarge,
    Read(axum::Error),
}

async fn read_body(body: axum::body::Body) -> Result<Vec<u8>, BodyError> {
    let mut bytes = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(BodyError::Read)?;
        if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(BodyError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The key of an `Authorization` header that uses the `Bearer` scheme, whose name is read in any
/// case (RFC 9110).
fn bearer_key(header: &str) -> Option<&str> {
    let (scheme, key) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(key)
}

fn too_large() -> Value {
    Failure::with_word(Code::InvalidRequest, ErrorCode::TooLarge, "the request body is over 256 KiB")
        .into_answer(&Value::Null)
}

/// The JSON-RPC answer to `body`, called by the caller named `caller`.
async fn answer(ops: &Operations, authority: &Authority, caller: String, body: &[u8]) -> Value {
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return Failure::new(Code::ParseError, "the body is not JSON").into_answer(&Value::Null);
    };
    let (id, call) = match envelope(body) {
        Ok(read) => read,
        Err((id, failure)) => return failure.into_answer(&id),
    };
    let access = match authority.resolve(&Who::key(&caller)).await {
        Ok(access) => access,
        Err(detail) => {
            tracing::error!(caller = %caller, %detail, "access resolution failed");
            return Failure::application(ErrorCode::Internal, "could not verify caller permissions").into_answer(&id);
        }
    };
    let permit = Permit::new(Actor::Client { name: caller }, access);
    match run(ops, &permit, call).await {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(failure) => failure.into_answer(&id),
    }
}

/// Whether `call` is a read-only RPC method (requiring `Access::can_view`).
///
/// Exhaustive over [`Request`] so any new RPC method must be classified at compile time.
fn is_read(call: &Request) -> bool {
    match call {
        Request::TasksList { .. }
        | Request::TasksGet { .. }
        | Request::PipelinesList { .. }
        | Request::PipelinesGet { .. }
        | Request::ChainsGet { .. }
        | Request::RunsList(..)
        | Request::RunsGet { .. }
        | Request::CalendarSchedules { .. }
        | Request::CalendarOccurrences { .. }
        | Request::SchedulesList { .. }
        | Request::QueuesList { .. }
        | Request::PausesList { .. }
        | Request::OverridesList { .. }
        | Request::BackfillsList { .. }
        | Request::BackfillsGet { .. }
        | Request::BackfillsDates { .. }
        | Request::AuditList { .. }
        | Request::ReportGet { .. } => true,
        Request::TasksStart { .. }
        | Request::ChainsCancel { .. }
        | Request::RunsCancel { .. }
        | Request::RunsRetry { .. }
        | Request::RunsMarkSucceeded { .. }
        | Request::RunsCheckNow { .. }
        | Request::SchedulesRunNow { .. }
        | Request::PausesAdd { .. }
        | Request::PausesRemove { .. }
        | Request::OverridesAdd { .. }
        | Request::OverridesRemove { .. }
        | Request::BackfillsStart { .. }
        | Request::BackfillsCancel { .. } => false,
    }
}

/// Reads the envelope of one call: its `id`, and its method and params as a [`Request`]. A failure
/// carries the `id` when the request had a valid one.
fn envelope(body: Value) -> Result<(Value, Request), (Value, Failure)> {
    let invalid = |message: &str| (Value::Null, Failure::new(Code::InvalidRequest, message));
    let mut fields = match body {
        Value::Object(fields) => fields,
        Value::Array(_) => return Err(invalid("batches are not supported; send one request per call")),
        _ => return Err(invalid("the body is not a JSON-RPC request object")),
    };
    let id = match fields.remove("id") {
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => id,
        Some(_) => return Err(invalid("`id` must be a string, a number or null")),
        None => return Err(invalid("every call needs an `id`; notifications are not supported")),
    };
    let invalid = |message: String| (id.clone(), Failure::new(Code::InvalidRequest, message));
    if fields.remove("jsonrpc") != Some(Value::String("2.0".to_owned())) {
        return Err(invalid("`jsonrpc` must be \"2.0\"".to_owned()));
    }
    let Some(Value::String(method)) = fields.remove("method") else {
        return Err(invalid("`method` must be a string".to_owned()));
    };
    let params = fields.remove("params").unwrap_or_else(|| Value::Object(Map::new()));
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(format!("a JSON-RPC request has no member `{unknown}`")));
    }
    if !Request::METHODS.contains(&method.as_str()) {
        return Err((id, Failure::new(Code::MethodNotFound, format!("there is no method {method}"))));
    }
    if !params.is_object() {
        return Err((id, Failure::with_word(Code::InvalidParams, ErrorCode::BadRequest, "`params` must be an object")));
    }
    if holds_nul(&params) {
        let message = "the params hold a NUL character, which cannot be stored";
        return Err((id, Failure::with_word(Code::InvalidParams, ErrorCode::BadRequest, message)));
    }
    match serde_json::from_value(json!({ "method": method, "params": params })) {
        Ok(call) => Ok((id, call)),
        Err(error) => Err((
            id,
            Failure::with_word(Code::InvalidParams, ErrorCode::BadRequest, format!("the params of {method}: {error}")),
        )),
    }
}

/// Runs the operation a call names, and its answer as JSON.
async fn run(ops: &Operations, by: &Permit, call: Request) -> Result<Value, Failure> {
    use crate::operations::{
        audit, backfill_results, backfills, calendar, chains, overrides, pauses, pipelines, queues, report, runs,
        schedules, start, tasks,
    };
    if is_read(&call) && !by.can_view() {
        return Err(Failure::application(ErrorCode::Forbidden, "not allowed to read"));
    }
    match call {
        Request::TasksList {} => value::<methods::TasksList>(tasks::tasks(ops).await),
        Request::TasksGet { name } => value::<methods::TasksGet>(tasks::task(ops, &name).await),
        Request::TasksStart { name, request, idempotency_key, preview } => {
            acted::<methods::TasksStart>(start::start(ops, by, mode(preview), &name, &request, idempotency_key).await)
        }
        Request::PipelinesList {} => value::<methods::PipelinesList>(pipelines::pipelines(ops).await),
        Request::PipelinesGet { name } => value::<methods::PipelinesGet>(pipelines::pipeline(ops, &name).await),
        Request::ChainsGet { id } => value::<methods::ChainsGet>(chains::chain(ops, id).await),
        Request::ChainsCancel { id, preview } => {
            acted::<methods::ChainsCancel>(chains::cancel_chain(ops, by, mode(preview), id).await)
        }
        Request::RunsList(query) => value::<methods::RunsList>(runs::runs(ops, &query).await),
        Request::RunsGet { id } => value::<methods::RunsGet>(runs::run(ops, id).await),
        Request::RunsCancel { id, preview } => {
            acted::<methods::RunsCancel>(runs::cancel_run(ops, by, mode(preview), id).await)
        }
        Request::RunsRetry { id, preview } => {
            acted::<methods::RunsRetry>(runs::retry(ops, by, mode(preview), id).await)
        }
        Request::RunsMarkSucceeded { id, request, preview } => {
            acted::<methods::RunsMarkSucceeded>(runs::mark_succeeded(ops, by, mode(preview), id, request).await)
        }
        Request::RunsCheckNow { id } => value::<methods::RunsCheckNow>(runs::check_now(ops, by, id).await),
        Request::CalendarSchedules { date, page } => {
            value::<methods::CalendarSchedules>(calendar::schedules(ops, date, &page).await)
        }
        Request::CalendarOccurrences { date, schedule, from, page } => value::<methods::CalendarOccurrences>(
            calendar::occurrences(ops, date, schedule.as_deref(), from, &page).await,
        ),
        Request::SchedulesList { task } => {
            value::<methods::SchedulesList>(schedules::schedules(ops, task.as_deref()).await)
        }
        Request::SchedulesRunNow { name, request, idempotency_key, preview } => acted::<methods::SchedulesRunNow>(
            start::start_schedule(ops, by, mode(preview), &name, &request, idempotency_key).await,
        ),
        Request::QueuesList {} => value::<methods::QueuesList>(queues::queues(ops).await),
        Request::PausesList { page } => value::<methods::PausesList>(pauses::pauses(ops, &page).await),
        Request::PausesAdd { kind, name, request, preview } => {
            by.require_any(Action::Pause).map_err(failure)?;
            let name = pause_name(kind, name)?;
            acted::<methods::PausesAdd>(pauses::pause(ops, by, mode(preview), kind, &name, request).await)
        }
        Request::PausesRemove { kind, name } => {
            by.require_any(Action::Resume).map_err(failure)?;
            let name = pause_name(kind, name)?;
            value::<methods::PausesRemove>(pauses::resume(ops, by, kind, &name).await)
        }
        Request::OverridesList { date, page } => {
            value::<methods::OverridesList>(overrides::overrides(ops, date, &page).await)
        }
        Request::OverridesAdd { request, preview } => {
            acted::<methods::OverridesAdd>(overrides::add_override(ops, by, mode(preview), request).await)
        }
        Request::OverridesRemove { id } => {
            value::<methods::OverridesRemove>(overrides::remove_override(ops, by, id).await)
        }
        Request::BackfillsList { task, page } => {
            value::<methods::BackfillsList>(backfills::backfills(ops, task.as_deref(), &page).await)
        }
        Request::BackfillsGet { id } => value::<methods::BackfillsGet>(backfill_results::results(ops, id).await),
        Request::BackfillsDates { id, not_done, page } => {
            value::<methods::BackfillsDates>(backfill_results::dates(ops, id, not_done, &page).await)
        }
        Request::BackfillsStart { request, preview } => {
            acted::<methods::BackfillsStart>(backfills::start_backfill(ops, by, mode(preview), request).await)
        }
        Request::BackfillsCancel { id } => {
            value::<methods::BackfillsCancel>(backfills::cancel_backfill(ops, by, id).await)
        }
        Request::AuditList { page } => {
            value::<methods::AuditList>(audit::audit(ops, &AuditFilters::default(), &page).await)
        }
        Request::ReportGet { days } => value::<methods::ReportGet>(report::report(ops, days).await),
    }
}

fn mode(preview: bool) -> Mode {
    if preview { Mode::Preview } else { Mode::Apply }
}

/// The name a pause is stored under: the one given, or [`PauseKind::EVERYTHING`] for the pause of
/// everything.
fn pause_name(kind: PauseKind, name: Option<String>) -> Result<String, Failure> {
    match (kind, name) {
        (PauseKind::All, None) => Ok(PauseKind::EVERYTHING.to_owned()),
        (PauseKind::All, Some(_)) => Err(Failure::with_word(
            Code::InvalidParams,
            ErrorCode::BadRequest,
            "the pause of everything takes no `name`; leave it out",
        )),
        (_, Some(name)) => Ok(name),
        (kind, None) => Err(Failure::with_word(
            Code::InvalidParams,
            ErrorCode::BadRequest,
            format!("name the {} to pause in `name`", kind.as_str()),
        )),
    }
}

/// The answer of a method, which must be the type its row in the table declares.
fn value<M: Method>(answer: Result<M::Answer, operations::Error>) -> Result<Value, Failure>
where
    M::Answer: Serialize,
{
    json(answer.map_err(failure)?)
}

/// The answer of a method that can be previewed: its declared type, or the preview.
fn acted<M: Previewable>(answer: Result<Acted<M::Answer>, operations::Error>) -> Result<Value, Failure>
where
    M::Answer: Serialize,
{
    match answer.map_err(failure)? {
        Acted::Previewed(preview) => json(preview),
        Acted::Done(done) => json(done),
    }
}

fn json<T: Serialize>(answer: T) -> Result<Value, Failure> {
    serde_json::to_value(answer).map_err(|error| {
        tracing::error!(%error, "an RPC result could not be written as JSON");
        Failure::application(ErrorCode::Internal, "the server failed to answer this call")
    })
}

/// The JSON-RPC error for an operation's error: its code, its error word and its sentence.
fn failure(error: operations::Error) -> Failure {
    match error {
        operations::Error::Forbidden(message) => Failure::application(ErrorCode::Forbidden, message),
        operations::Error::NotFound(message) => Failure::application(ErrorCode::NotFound, message),
        operations::Error::BadRequest(message) => {
            Failure::with_word(Code::InvalidParams, ErrorCode::BadRequest, message)
        }
        operations::Error::Conflict(message) => Failure::application(ErrorCode::Conflict, message),
        operations::Error::KeyUsed => Failure::application(ErrorCode::Conflict, error.to_string()),
        operations::Error::BadInput(message) => Failure::application(ErrorCode::BadInput, message),
        operations::Error::RuleFailed(_) => {
            tracing::error!(%error, "a rule of the product failed in an RPC call");
            Failure::application(ErrorCode::RuleFailed, error.to_string())
        }
        operations::Error::Database(error) => {
            tracing::error!(%error, "a database error in an RPC call");
            if is_passing(&error) {
                let message = "the server's database could not answer just now; try again";
                Failure::application(ErrorCode::Database, message)
            } else {
                Failure::application(ErrorCode::Internal, "the server failed to answer this call")
            }
        }
    }
}

/// Whether the same request could succeed later: the database could not be reached, or refused
/// this statement for a passing reason, as opposed to failing it for good.
pub(crate) fn is_passing(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::Protocol(_)
        | sqlx::Error::WorkerCrashed => true,
        // FATAL or PANIC: Postgres refused or dropped the connection (not accepting connections, a
        // shutdown, too many clients). Class 08: connection exceptions; class 40: deadlock and
        // serialisation failures; 57014: the statement timeout; 55P03: a lock not available;
        // 25006: a read-only server, as after a failover.
        sqlx::Error::Database(error) => error.try_downcast_ref::<PgDatabaseError>().is_some_and(|error| {
            let code = error.code();
            matches!(error.severity(), PgSeverity::Fatal | PgSeverity::Panic)
                || code.starts_with("08")
                || code.starts_with("40")
                || matches!(code, "57014" | "55P03" | "25006")
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use downbeat_client::types::{
        BackfillRequest, MarkSucceededRequest, OverrideRequest, PageRequest, PauseKind, PauseRequest, RunsQuery,
        StartRequest,
    };
    use jiff::civil::date;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn only_a_database_failure_that_may_pass_is_passing() {
        let io = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        for error in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(io),
            sqlx::Error::Protocol("cut".into()),
        ] {
            assert!(is_passing(&error), "{error}");
        }
        for error in [sqlx::Error::RowNotFound, sqlx::Error::ColumnNotFound("missing".into())] {
            assert!(!is_passing(&error), "{error}");
        }
    }

    #[test]
    fn is_read_classifies_all_rpc_methods() {
        let id = Uuid::nil();
        let page = PageRequest::default();
        let sample_requests = [
            Request::TasksList {},
            Request::TasksGet { name: "t".into() },
            Request::TasksStart {
                name: "t".into(),
                request: StartRequest::default(),
                idempotency_key: None,
                preview: false,
            },
            Request::PipelinesList {},
            Request::PipelinesGet { name: "p".into() },
            Request::ChainsGet { id },
            Request::ChainsCancel { id, preview: false },
            Request::RunsList(RunsQuery::default()),
            Request::RunsGet { id },
            Request::RunsCancel { id, preview: false },
            Request::RunsRetry { id, preview: false },
            Request::RunsMarkSucceeded { id, request: MarkSucceededRequest::new("n"), preview: false },
            Request::RunsCheckNow { id },
            Request::CalendarSchedules { date: None, page: page.clone() },
            Request::CalendarOccurrences { date: None, schedule: None, from: None, page: page.clone() },
            Request::SchedulesList { task: None },
            Request::SchedulesRunNow {
                name: "s".into(),
                request: StartRequest::default(),
                idempotency_key: None,
                preview: false,
            },
            Request::QueuesList {},
            Request::PausesList { page: page.clone() },
            Request::PausesAdd {
                kind: PauseKind::Task,
                name: Some("t".into()),
                request: PauseRequest::new("n"),
                preview: false,
            },
            Request::PausesRemove { kind: PauseKind::Task, name: Some("t".into()) },
            Request::OverridesList { date: None, page: page.clone() },
            Request::OverridesAdd { request: OverrideRequest::new(["s"], date(2030, 1, 7), "n"), preview: false },
            Request::OverridesRemove { id: 1 },
            Request::BackfillsList { task: None, page: page.clone() },
            Request::BackfillsGet { id: 1 },
            Request::BackfillsDates { id: 1, not_done: false, page: page.clone() },
            Request::BackfillsStart {
                request: BackfillRequest::new("t", date(2030, 1, 7), date(2030, 1, 8)),
                preview: false,
            },
            Request::BackfillsCancel { id: 1 },
            Request::AuditList { page },
            Request::ReportGet { days: None },
        ];

        let seen: BTreeSet<&str> = sample_requests.iter().map(Request::method).collect();
        let declared: BTreeSet<&str> = Request::METHODS.iter().copied().collect();
        assert_eq!(seen, declared, "every Request::METHODS entry must be sampled");

        let reads = sample_requests.iter().filter(|req| is_read(req)).count();
        let writes = sample_requests.iter().filter(|req| !is_read(req)).count();
        assert_eq!(reads, 18);
        assert_eq!(writes, 13);
        assert_eq!(reads + writes, Request::METHODS.len());
    }
}
