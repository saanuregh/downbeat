//! [`Client`]: calls a server's RPC from Rust.

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::types::{ErrorCode, Preview, StartRequest, Started};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Code, Method, Previewable, TaskDeclaration, methods};

/// Default time a call may take before it fails, so a server that never answers cannot hold the
/// caller forever.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long establishing a TCP/TLS connection may take before failing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest response body a client will read from the server (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Cap upfront buffer allocation from an untrusted `Content-Length` header.
const MAX_INITIAL_CAPACITY: usize = 64 * 1024;

/// Calls one server's RPC with one caller's key. Cloning it is cheap and shares its connections.
#[derive(Clone)]
pub struct Client {
    http: Option<reqwest::Client>,
    this_machine: bool,
    plain_http: bool,
    url: Result<String, String>,
    key: String,
    timeout: Duration,
    next_id: Arc<AtomicU64>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("url", &self.url.as_deref().unwrap_or("<invalid>")).finish_non_exhaustive()
    }
}

/// Why a call did not answer a result.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The server's base URL is not a valid `http` or `https` URL without a query or fragment.
    #[error("invalid server URL: {0}")]
    InvalidUrl(String),
    /// The call did not reach the server, or its answer did not arrive.
    #[error("the server could not be reached")]
    Unreachable(#[source] reqwest::Error),
    /// The server answered with a JSON-RPC error. It prints its message and its error word, or its
    /// code when it has no word.
    #[error("{message} ({})", what_refused(*code, *error_code))]
    Refused {
        /// The JSON-RPC error code.
        code: Code,
        /// What went wrong, as a sentence.
        message: String,
        /// The API's error word, such as `not_found`: what a caller branches on. Every
        /// [`Code::Application`] error has one.
        error_code: Option<ErrorCode>,
    },
    /// The answer is not a JSON-RPC answer to this call.
    #[error("the server's answer is not a JSON-RPC answer to this call (HTTP {status})")]
    NotAnAnswer {
        /// The answer's HTTP status.
        status: u16,
        /// The JSON error, when the body did not parse as an answer at all.
        #[source]
        source: Option<serde_json::Error>,
    },
    /// The result does not read as the method's answer.
    #[error("the result is not the type asked for")]
    UnexpectedResult(#[source] serde_json::Error),
    /// The input of a [`Client::start`] could not be written as JSON; nothing was sent.
    #[error("the task's input could not be written as JSON")]
    Input(#[source] serde_json::Error),
}

/// A refusal's error word, or its JSON-RPC code when it has no word.
fn what_refused(code: Code, word: Option<ErrorCode>) -> String {
    word.map_or_else(|| format!("JSON-RPC error {}", code.number()), |word| word.as_str().to_owned())
}

/// Reads a present JSON value (including `null`) as `Some(Value)`, leaving an absent field `None`.
fn present_value<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// A JSON-RPC answer, as the server writes it.
#[derive(Deserialize)]
struct Answer {
    jsonrpc: String,
    id: Value,
    #[serde(default, deserialize_with = "present_value")]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ErrorObject>,
}

#[derive(Deserialize)]
struct ErrorObject {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<ErrorData>,
}

#[derive(Deserialize)]
struct ErrorData {
    code: ErrorCode,
}

impl Client {
    /// A client of the server at `base_url` (such as `https://server.example`), calling with
    /// `key`, a key it trusts. The key goes in every call, so the client calls only
    /// over HTTPS, except to this machine (`http://127.0.0.1:7400`), and never follows HTTP
    /// redirects; a call to another host over plain HTTP fails as [`Error::Unreachable`], and a
    /// malformed `base_url` fails as [`Error::InvalidUrl`]. A call fails as [`Error::Unreachable`]
    /// if it has not answered within the timeout (30 seconds by default; change it with
    /// [`Client::with_timeout`]) or when TLS certificates could not be loaded for an HTTPS server. A
    /// call to this machine never goes through a proxy.
    pub fn new(base_url: &str, key: impl Into<String>) -> Client {
        let (url, this_machine, plain_http, http) = match validate_base_url(base_url) {
            Ok((url, this_machine, plain_http)) => {
                (Ok(url), this_machine, plain_http, build_http_client(this_machine, plain_http).ok())
            }
            Err(reason) => (Err(reason), false, false, None),
        };
        Client {
            http,
            this_machine,
            plain_http,
            url,
            key: key.into(),
            timeout: CALL_TIMEOUT,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Sets how long each call may take before failing with [`Error::Unreachable`]. Defaults to
    /// 30 seconds.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Makes one call and answers its result, typed by the method: a struct in
    /// [`methods`](crate::methods) answers its own type, such as `RunView` for
    /// [`RunsGet`](methods::RunsGet), and a [`Request`](crate::Request) answers JSON.
    ///
    /// ```
    /// use downbeat_client::methods::RunsGet;
    ///
    /// async fn status(client: &downbeat_client::Client, id: uuid::Uuid) -> Result<(), downbeat_client::Error> {
    ///     let run = client.call(RunsGet { id }).await?;
    ///     println!("{:?}", run.status);
    ///     Ok(())
    /// }
    /// ```
    pub async fn call<M: Method>(&self, method: M) -> Result<M::Answer, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = method.write_jsonrpc(id).expect("a request is always JSON");
        decode(self.send(id, body).await?)
    }

    /// Asks what a call would do, as a [`Preview`]. It changes nothing.
    pub async fn preview<M: Previewable>(&self, method: M) -> Result<Preview, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = method.write_preview_jsonrpc(id).expect("a request is always JSON");
        decode(self.send(id, body).await?)
    }

    /// Sends one JSON-RPC request body with `id`, and answers its result as JSON.
    async fn send(&self, id: u64, body: Vec<u8>) -> Result<Value, Error> {
        let url = self.url.as_ref().map_err(|reason| Error::InvalidUrl(reason.clone()))?;
        let built;
        let http = if let Some(http) = &self.http {
            http
        } else {
            built = build_http_client(self.this_machine, self.plain_http).map_err(Error::Unreachable)?;
            &built
        };
        let response = http
            .post(url)
            .timeout(self.timeout)
            .bearer_auth(&self.key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(Error::Unreachable)?;
        let status = response.status().as_u16();
        let bytes = read_bounded(response, status, MAX_RESPONSE_BYTES).await?;
        parse_answer(status, id, &bytes)
    }

    /// Starts a task declared with [`declare_task!`](crate::declare_task), so the compiler checks the
    /// input. Await the result, optionally after setting the start's options, such as
    /// `.priority(…)` or `.idempotency_key(…)`. It is `tasks.start`; for a preview, pass
    /// [`TasksStart`](methods::TasksStart) to [`Client::preview`].
    pub fn start<J: TaskDeclaration>(&self, _task: J, input: &J::Input) -> ClientStart<'_> {
        ClientStart {
            client: self,
            task: J::NAME,
            request: serde_json::to_value(input).map(StartRequest::new),
            key: None,
        }
    }
}

/// A pending [`Client::start`]; await it.
#[must_use = "a start does nothing until it is awaited"]
#[derive(Debug)]
pub struct ClientStart<'a> {
    client: &'a Client,
    task: &'static str,
    request: Result<StartRequest, serde_json::Error>,
    key: Option<String>,
}

impl ClientStart<'_> {
    crate::start_setters!(|this| this.request.as_mut().ok());

    /// A key that makes repeating this start, by the same caller, answer the run it first made.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
}

impl<'a> IntoFuture for ClientStart<'a> {
    type Output = Result<Started, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<Started, Error>> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let start = methods::TasksStart {
                name: self.task.to_owned(),
                request: self.request.map_err(Error::Input)?,
                idempotency_key: self.key,
            };
            self.client.call(start).await
        })
    }
}

/// A call's result, read as `T`.
fn decode<T: DeserializeOwned>(result: Value) -> Result<T, Error> {
    serde_json::from_value(result).map_err(Error::UnexpectedResult)
}

/// Reads a response body up to `max_bytes`, failing with [`Error::NotAnAnswer`] if larger.
async fn read_bounded(mut response: reqwest::Response, status: u16, max_bytes: usize) -> Result<Vec<u8>, Error> {
    let initial = match response.content_length() {
        Some(len) if len > max_bytes as u64 => return Err(Error::NotAnAnswer { status, source: None }),
        Some(len) => usize::try_from(len).unwrap_or(0).min(MAX_INITIAL_CAPACITY),
        None => 0,
    };
    let mut bytes = Vec::with_capacity(initial);
    while let Some(chunk) = response.chunk().await.map_err(Error::Unreachable)? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(Error::NotAnAnswer { status, source: None });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Validates an HTTP JSON-RPC 2.0 response for request `id`: `result` requires HTTP 200 and a
/// matching `id`; `error` requires HTTP 200 or 401 (unauthenticated) and either a matching or null
/// `id`; `result` and `error` are mutually exclusive.
fn parse_answer(status: u16, id: u64, bytes: &[u8]) -> Result<Value, Error> {
    let answer: Answer =
        serde_json::from_slice(bytes).map_err(|source| Error::NotAnAnswer { status, source: Some(source) })?;
    let not_an_answer = || Error::NotAnAnswer { status, source: None };
    if answer.jsonrpc != "2.0" {
        return Err(not_an_answer());
    }
    match (answer.result, answer.error) {
        (Some(result), None) if status == 200 && answer.id == id => Ok(result),
        (None, Some(error)) if matches!(status, 200 | 401) && (answer.id == id || answer.id.is_null()) => {
            Err(Error::Refused {
                code: Code::from_number(error.code),
                message: error.message,
                error_code: error.data.map(|data| data.code),
            })
        }
        _ => Err(not_an_answer()),
    }
}

/// What calls are made with, for a server on `this_machine` or another host. A proxy would read a
/// call to this machine, and its key, in plain text. Plain HTTP to this machine never negotiates
/// TLS, so it still builds on hosts without a CA bundle; HTTPS clients never fall back to empty
/// roots.
fn build_http_client(this_machine: bool, plain_http: bool) -> Result<reqwest::Client, reqwest::Error> {
    let settings = || {
        let client = reqwest::Client::builder()
            .https_only(!this_machine)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if this_machine { client.no_proxy() } else { client }
    };
    match settings().build() {
        Ok(client) => Ok(client),
        Err(_) if this_machine && plain_http => settings().tls_certs_only([]).build(),
        Err(error) => Err(error),
    }
}

/// Validates `base_url` as an `http` or `https` URL with a host and no query or fragment, returning
/// the `/rpc` endpoint URL, whether it names this machine, and whether its scheme is plain `http`.
fn validate_base_url(base_url: &str) -> Result<(String, bool, bool), String> {
    let url = reqwest::Url::parse(base_url).map_err(|error| error.to_string())?;
    let plain_http = match url.scheme() {
        "http" => true,
        "https" => false,
        scheme => return Err(format!("unsupported scheme `{scheme}`: expected http or https")),
    };
    if !url.has_host() {
        return Err("missing host".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("base URL must not include a query or fragment".to_owned());
    }
    Ok((format!("{}/rpc", url.as_str().trim_end_matches('/')), is_this_machine_url(&url), plain_http))
}

/// Whether `url` names this machine, where plain HTTP never leaves it.
fn is_this_machine_url(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{Client, Error, parse_answer, validate_base_url};
    use crate::Code;
    use crate::methods::TasksList;
    use crate::types::ErrorCode;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    fn is_this_machine(base_url: &str) -> bool {
        validate_base_url(base_url).is_ok_and(|(_, this_machine, _)| this_machine)
    }

    // Polled once, without a runtime: a call that tried to connect could not finish here.
    #[test]
    fn a_call_over_plain_http_to_another_host_is_refused_before_it_connects() {
        let client = Client::new("http://server.example", "the key");
        let mut call = pin!(client.call(TasksList {}));
        let Poll::Ready(answer) = call.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("the call should be refused at once, not wait on the network");
        };
        let Err(Error::Unreachable(source)) = answer else { panic!("{answer:?}") };
        assert!(source.is_builder(), "refused before any connection: {source:?}");
    }

    #[test]
    fn invalid_base_urls_are_refused_before_connecting() {
        for bad in ["not a url", "ftp://server.example", "https://server.example?x=1", "https://server.example#frag"] {
            let client = Client::new(bad, "the key");
            let mut call = pin!(client.call(TasksList {}));
            let Poll::Ready(answer) = call.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
                panic!("{bad}: should fail immediately");
            };
            assert!(matches!(answer, Err(Error::InvalidUrl(_))), "{bad}: got {answer:?}");
        }
        let (rpc, this_machine, plain_http) = validate_base_url(" https://server.example/api/ ").unwrap();
        assert_eq!((rpc.as_str(), this_machine, plain_http), ("https://server.example/api/rpc", false, false));
    }

    #[test]
    fn only_loopback_addresses_are_this_machine() {
        for url in ["http://127.0.0.1:7400", "http://localhost:7400/", "http://[::1]:7400", "http://LOCALHOST"] {
            assert!(is_this_machine(url), "{url}");
        }
        for url in ["http://server.internal:7400", "http://10.0.0.5", "https://example.com", "not a url"] {
            assert!(!is_this_machine(url), "{url}");
        }
    }

    #[test]
    fn parse_answer_checks_http_status_id_and_mutual_exclusion() {
        // Matching id on HTTP 200 succeeds (including an explicit `null` result).
        assert_eq!(parse_answer(200, 7, br#"{"jsonrpc":"2.0","id":7,"result":[]}"#).unwrap(), serde_json::json!([]));
        assert_eq!(
            parse_answer(200, 7, br#"{"jsonrpc":"2.0","id":7,"result":null}"#).unwrap(),
            serde_json::Value::Null
        );

        // Error on HTTP 200 (matching id or null id) and HTTP 401 (null id) is Refused.
        let refused = parse_answer(
            401,
            7,
            br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"denied","data":{"code":"unauthenticated"}}}"#,
        )
        .unwrap_err();
        assert!(
            matches!(
                refused,
                Error::Refused { code: Code::Application, error_code: Some(ErrorCode::Unauthenticated), .. }
            ),
            "{refused:?}"
        );
        let err_200 =
            parse_answer(200, 7, br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"no method"}}"#)
                .unwrap_err();
        assert!(matches!(err_200, Error::Refused { code: Code::MethodNotFound, .. }), "{err_200:?}");
        let forbidden = parse_answer(
            200,
            7,
            br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32000,"message":"not allowed","data":{"code":"forbidden"}}}"#,
        )
        .unwrap_err();
        assert!(
            matches!(forbidden, Error::Refused { code: Code::Application, error_code: Some(ErrorCode::Forbidden), .. }),
            "{forbidden:?}"
        );

        // Non-200 result, non-200/401 error, mismatched error id, or both result and error are NotAnAnswer.
        let rejected = [
            (201, br#"{"jsonrpc":"2.0","id":7,"result":[]}"#.as_slice()),
            (500, br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32000,"message":"proxy"}}"#.as_slice()),
            (200, br#"{"jsonrpc":"2.0","id":8,"error":{"code":-32000,"message":"wrong id"}}"#.as_slice()),
            (200, br#"{"jsonrpc":"2.0","id":7,"result":[],"error":{"code":-32000,"message":"both"}}"#.as_slice()),
            (
                200,
                br#"{"jsonrpc":"2.0","id":7,"result":null,"error":{"code":-32000,"message":"both null"}}"#.as_slice(),
            ),
        ];
        for (status, body) in rejected {
            let err = parse_answer(status, 7, body).unwrap_err();
            assert!(
                matches!(err, Error::NotAnAnswer { status: s, source: None } if s == status),
                "status={status} body={}: got {err:?}",
                String::from_utf8_lossy(body)
            );
        }
    }
}
