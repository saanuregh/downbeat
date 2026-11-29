//! The client: a builder that sets up the secure connection, and the signed request every endpoint
//! method in `endpoints.rs` sends.

use std::sync::Arc;
use std::time::Duration;

use downbeat_api::types::Version;
use downbeat_api::{
    API_VERSION, Claims, DEVELOPMENT_AUDIENCE, IDEMPOTENCY_HEADER, PrivateKey, RequestBinding, Scope, development_key,
    sign,
};
use reqwest::{Method, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Error;
use crate::paths_and_answers::decode;

/// Sets up a [`Client`].
#[derive(Debug)]
pub struct Builder {
    base: String,
    caller: Option<String>,
    audience: Option<String>,
    key: Option<PrivateKey>,
    ca: Option<reqwest::Certificate>,
    scope: Scope,
    jobs: Option<Vec<String>>,
    timeout: Duration,
}

impl Builder {
    /// The trusted caller this client signs as: its name in the scheduler's callers file.
    #[must_use]
    pub fn caller(mut self, name: &str) -> Self {
        self.caller = Some(name.to_owned());
        self
    }

    /// The scheduler's audience, as its callers file names it.
    #[must_use]
    pub fn audience(mut self, audience: &str) -> Self {
        self.audience = Some(audience.to_owned());
        self
    }

    /// The private key to sign with. To rotate it, list the new public key beside the old one in
    /// the scheduler's callers file, switch this client to the new key, then remove the old one.
    #[must_use]
    pub fn key(mut self, key: PrivateKey) -> Self {
        self.key = Some(key);
        self
    }

    /// The private key from a PKCS#8 PEM file.
    pub fn key_from_file(self, path: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        let pem = std::fs::read_to_string(path.as_ref())
            .map_err(|error| Error::Setup(format!("reading {}: {error}", path.as_ref().display())))?;
        Ok(self.key(PrivateKey::from_pem(&pem)?))
    }

    /// The private key from an environment variable holding PKCS#8 PEM.
    pub fn key_from_env(self, variable: &str) -> Result<Self, Error> {
        // The error's own text would quote a value that is not UTF-8, and this one is a secret.
        let pem = std::env::var(variable).map_err(|error| {
            Error::Setup(match error {
                std::env::VarError::NotPresent => format!("{variable} is not set"),
                std::env::VarError::NotUnicode(_) => format!("{variable} is not valid UTF-8"),
            })
        })?;
        Ok(self.key(PrivateKey::from_pem(&pem)?))
    }

    /// Trust this certificate authority (PEM) instead of the system's.
    pub fn certificate_authority(mut self, pem: &[u8]) -> Result<Self, Error> {
        self.ca = Some(reqwest::Certificate::from_pem(pem).map_err(Error::connection)?);
        Ok(self)
    }

    /// The most a token from this client asks for. Default: `operate`.
    #[must_use]
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// Limit every token to these jobs; required when the scheduler limits this caller to some.
    #[must_use]
    pub fn jobs<I: IntoIterator<Item = S>, S: Into<String>>(mut self, jobs: I) -> Self {
        self.jobs = Some(jobs.into_iter().map(Into::into).collect());
        self
    }

    /// How long one request may take. Default: 30 seconds.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// For a scheduler started with `--local`: the development key, the `local` audience, plain
    /// HTTP on this machine.
    #[must_use]
    pub fn local(mut self) -> Self {
        self.caller = Some("local".to_owned());
        self.audience = Some(DEVELOPMENT_AUDIENCE.to_owned());
        self.key = Some(development_key());
        self.scope = Scope::Administer;
        self
    }

    /// Checks the setup and the scheduler's API version.
    pub async fn connect(self) -> Result<Client, Error> {
        let base = Url::parse(&self.base).map_err(|error| Error::Setup(format!("{}: {error}", self.base)))?;
        let local = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
        if base.scheme() != "https" && !local {
            return Err(Error::Setup(
                "the scheduler's address must be https; plain http is only for a scheduler on this machine".into(),
            ));
        }
        let caller = self.caller.ok_or_else(|| Error::Setup("name the caller with .caller(…)".into()))?;
        let audience =
            self.audience.ok_or_else(|| Error::Setup("name the scheduler's audience with .audience(…)".into()))?;
        let key = self
            .key
            .ok_or_else(|| Error::Setup("add a key with .key(…), .key_from_file(…) or .key_from_env(…)".into()))?;
        let mut http = reqwest::Client::builder()
            .timeout(self.timeout)
            .https_only(!local)
            .user_agent(concat!("downbeat-client/", env!("CARGO_PKG_VERSION")));
        if let Some(ca) = self.ca {
            http = http.tls_certs_only([ca]);
        }
        let client = Client {
            connection: Arc::new(Connection {
                http: http.build().map_err(Error::connection)?,
                base,
                caller: caller.clone(),
                audience,
                key,
            }),
            actor: caller,
            scope: self.scope,
            jobs: self.jobs,
        };
        let version: Version = client.unsigned_get("/version").await?;
        let supported = vec![API_VERSION.saturating_sub(1), API_VERSION];
        if !supported.contains(&version.api) {
            return Err(Error::Version { spoken: version.api, supported });
        }
        Ok(client)
    }
}

/// A connection to one scheduler's control API, signing as one actor. Cheap to clone: clones share
/// the connection.
#[derive(Debug, Clone)]
pub struct Client {
    pub(crate) connection: Arc<Connection>,
    actor: String,
    scope: Scope,
    jobs: Option<Vec<String>>,
}

/// What every actor's client shares: the HTTP connection and who signs.
#[derive(Debug)]
pub(crate) struct Connection {
    http: reqwest::Client,
    base: Url,
    caller: String,
    audience: String,
    key: PrivateKey,
}

impl Client {
    /// Starts setting up a client for the scheduler at `base_url`.
    pub fn builder(base_url: &str) -> Builder {
        Builder {
            base: base_url.trim_end_matches('/').to_owned(),
            caller: None,
            audience: None,
            key: None,
            ca: None,
            scope: Scope::Operate,
            jobs: None,
            timeout: Duration::from_secs(30),
        }
    }

    /// The same connection, acting for someone else, with the scope and jobs decided for them: a
    /// console passes on the signed-in person. Only a caller with `acts_for_people = true` may.
    #[must_use]
    pub fn acting_for(&self, actor: &str, scope: Scope, jobs: Option<Vec<String>>) -> Client {
        Client { connection: Arc::clone(&self.connection), actor: actor.to_owned(), scope, jobs }
    }

    async fn unsigned_get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        let url = self.connection.base.join(path).map_err(|error| Error::Setup(error.to_string()))?;
        decode(self.connection.http.get(url).send().await.map_err(Error::connection)?).await
    }

    /// Sends one signed request with these exact body bytes.
    pub(crate) async fn send(
        &self,
        method: Method,
        path_and_query: &str,
        body: Vec<u8>,
        idempotency_key: Option<&str>,
    ) -> Result<reqwest::Response, Error> {
        let connection = &self.connection;
        let url = connection.base.join(path_and_query).map_err(|error| Error::Setup(error.to_string()))?;
        let sent = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let binding = RequestBinding { method: method.as_str(), path_and_query: &sent, body: &body };
        let now = chrono::Utc::now().timestamp();
        let claims = Claims::for_request(
            &connection.caller,
            &self.actor,
            &connection.audience,
            self.scope,
            self.jobs.clone(),
            binding,
            now,
        );
        let token = sign(&connection.key, &claims);
        let mut request = connection.http.request(method, url).bearer_auth(token);
        if !body.is_empty() {
            request = request.header(reqwest::header::CONTENT_TYPE, "application/json").body(body);
        }
        if let Some(key) = idempotency_key {
            request = request.header(IDEMPOTENCY_HEADER, key);
        }
        request.send().await.map_err(Error::connection)
    }

    /// A signed GET of `path_and_query`, decoded as `T`.
    pub(crate) async fn get<T: DeserializeOwned>(&self, path_and_query: &str) -> Result<T, Error> {
        decode(self.send(Method::GET, path_and_query, Vec::new(), None).await?).await
    }

    /// A signed POST of `body` to `path_and_query`, decoded as `T`.
    pub(crate) async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path_and_query: &str,
        body: Option<&B>,
        idempotency_key: Option<&str>,
    ) -> Result<T, Error> {
        let bytes = match body {
            Some(body) => serde_json::to_vec(body).map_err(|error| Error::Setup(error.to_string()))?,
            None => Vec::new(),
        };
        decode(self.send(Method::POST, path_and_query, bytes, idempotency_key).await?).await
    }

    /// A signed PUT of `body` to `path_and_query`, decoded as `T`.
    pub(crate) async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path_and_query: &str,
        body: &B,
    ) -> Result<T, Error> {
        let bytes = serde_json::to_vec(body).map_err(|error| Error::Setup(error.to_string()))?;
        decode(self.send(Method::PUT, path_and_query, bytes, None).await?).await
    }

    /// A signed DELETE of `path_and_query`, decoded as `T`.
    pub(crate) async fn delete<T: DeserializeOwned>(&self, path_and_query: &str) -> Result<T, Error> {
        decode(self.send(Method::DELETE, path_and_query, Vec::new(), None).await?).await
    }
}
