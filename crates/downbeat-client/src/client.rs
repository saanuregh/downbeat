//! [`Client`]: calls a server's RPC from Rust.

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::types::{ErrorCode, Preview, StartRequest, Started};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Code, Method, Previewable, Request, TaskDeclaration, methods};

/// How long a call may take before it fails, so a server that never answers cannot hold the
/// caller forever.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest response body a client will read from the server (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Cap upfront buffer allocation from an untrusted `Content-Length` header.
const MAX_INITIAL_CAPACITY: usize = 64 * 1024;

/// Calls one server's RPC with one caller's key. Cloning it is cheap and shares its connections.
#[derive(Clone)]
pub struct Client {
    /// Empty when it could not be built, as on a machine without CA certificates: each call then tries
    /// again, and fails with the reason until one succeeds.
    http: Arc<OnceLock<reqwest::Client>>,
    this_machine: bool,
    url: String,
    key: String,
    next_id: Arc<AtomicU64>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("url", &self.url).finish_non_exhaustive()
    }
}

/// Why a call did not answer a result.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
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

/// A JSON-RPC answer, as the server writes it.
#[derive(Deserialize)]
struct Answer {
    jsonrpc: String,
    id: Value,
    #[serde(default)]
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
    /// redirects; a call to another host over plain HTTP fails as [`Error::Unreachable`]. So does a
    /// call that has not answered after 30 seconds, and every call on a machine without CA
    /// certificates. A call to this machine never goes through a proxy.
    pub fn new(base_url: &str, key: impl Into<String>) -> Client {
        let this_machine = is_this_machine(base_url);
        Client {
            http: Arc::new(http_client(this_machine).map_or_else(|_| OnceLock::new(), OnceLock::from)),
            this_machine,
            url: format!("{}/rpc", base_url.trim_end_matches('/')),
            key: key.into(),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Makes one call and answers its result, typed by the method: a struct in
    /// [`methods`](crate::methods) answers its own type, such as `RunView` for
    /// [`RunsGet`](methods::RunsGet), and a [`Request`] answers JSON.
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
        decode(self.send(method.into()).await?)
    }

    /// Asks what a call would do, as a [`Preview`]. It changes nothing.
    pub async fn preview<M: Previewable>(&self, method: M) -> Result<Preview, Error> {
        decode(self.send(method.into_preview()).await?)
    }

    /// Sends one call, and answers its result as JSON.
    async fn send(&self, request: Request) -> Result<Value, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut body = serde_json::to_value(&request).expect("a request is always JSON");
        body["jsonrpc"] = "2.0".into();
        body["id"] = id.into();
        let http = if let Some(http) = self.http.get() {
            http
        } else {
            let http = http_client(self.this_machine).map_err(Error::Unreachable)?;
            self.http.get_or_init(|| http)
        };
        let response =
            http.post(&self.url).bearer_auth(&self.key).json(&body).send().await.map_err(Error::Unreachable)?;
        let status = response.status().as_u16();
        let bytes = read_bounded(response, status, MAX_RESPONSE_BYTES).await?;
        let answer: Answer =
            serde_json::from_slice(&bytes).map_err(|source| Error::NotAnAnswer { status, source: Some(source) })?;
        let not_an_answer = || Error::NotAnAnswer { status, source: None };
        if answer.jsonrpc != "2.0" {
            return Err(not_an_answer());
        }
        match (answer.result, answer.error) {
            (_, Some(error)) => Err(Error::Refused {
                code: Code::from_number(error.code),
                message: error.message,
                error_code: error.data.map(|data| data.code),
            }),
            (Some(result), None) if answer.id == id => Ok(result),
            _ => Err(not_an_answer()),
        }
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

/// What calls are made with, for a server on `this_machine` or another host. A proxy would read a call
/// to this machine, and its key, in plain text.
fn http_client(this_machine: bool) -> reqwest::Result<reqwest::Client> {
    let client = reqwest::Client::builder()
        .https_only(!this_machine)
        .timeout(CALL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    if this_machine { client.no_proxy() } else { client }.build()
}

/// Whether `base_url` names this machine, where plain HTTP never leaves it.
fn is_this_machine(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{Client, Error, is_this_machine};
    use crate::methods::TasksList;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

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
    fn only_loopback_addresses_are_this_machine() {
        for url in ["http://127.0.0.1:7400", "http://localhost:7400/", "http://[::1]:7400", "http://LOCALHOST"] {
            assert!(is_this_machine(url), "{url}");
        }
        for url in ["http://server.internal:7400", "http://10.0.0.5", "https://example.com", "not a url"] {
            assert!(!is_this_machine(url), "{url}");
        }
    }
}
