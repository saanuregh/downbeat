//! A small fake OpenID Connect provider that checks PKCE and signs identity tokens with RS256, and
//! the server serving the console configured to sign people in through it.

#![allow(dead_code, unreachable_pub)]

use downbeat_e2e::ScheduleGroup;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Query, State};
use axum::response::Redirect;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::console::{seal, set_cookies};
use crate::support::{self, Database, SOON};

/// The session cookie's name: the console's own address is plain http on this machine, so it
/// goes without `Secure` and the `__Host-` prefix.
pub const SESSION: &str = "downbeat_session";
/// What starts the name of a sign-in-in-progress cookie, likewise; the sign-in's `state` ends it.
pub const SIGN_IN: &str = "downbeat_sign_in_";

/// The `Set-Cookie` headers among a response's `headers` for sign-ins in progress, whole.
pub fn sign_in_cookies(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    let set = headers.get_all("set-cookie").iter().filter_map(|value| value.to_str().ok());
    set.filter(|value| value.trim_start_matches("__Host-").starts_with(SIGN_IN)).map(str::to_owned).collect()
}

/// How the provider spoils the next identity token it hands out.
#[derive(Debug, Clone, Copy)]
pub enum Spoil {
    /// Signed by a key the provider does not publish.
    OtherKey,
    OtherIssuer,
    OtherAudience,
    /// A nonce other than the one the console sent.
    WrongNonce,
    Expired,
    /// Signed with RS512 by the key the provider publishes.
    Rs512,
    /// No `email` claim at all.
    NoEmail,
}

/// The fake provider's state: who signs in next, how their token is spoiled, and the sign-ins in
/// progress.
#[derive(Clone)]
pub struct Provider {
    pub base: String,
    keys: Arc<Keys>,
    rotated: Arc<AtomicBool>,
    pub discovery_hits: Arc<AtomicUsize>,
    pub token_hits: Arc<AtomicUsize>,
    pub next_email: Arc<Mutex<String>>,
    pub next_spoil: Arc<Mutex<Option<Spoil>>>,
    extra_claims: Arc<Mutex<serde_json::Map<String, Value>>>,
    /// The signature algorithms the discovery document lists.
    listed: Vec<String>,
    pending: Arc<Mutex<HashMap<String, (String, String)>>>,
}

impl Provider {
    /// Switches the provider's active signing key and published JWKS to a new key (`k2`).
    pub fn rotate_key(&self) {
        self.rotated.store(true, Ordering::SeqCst);
    }

    /// Signs in this person at the next sign-in.
    pub fn next(&self, email: &str) {
        *self.next_email.lock().unwrap() = email.into();
    }

    /// Attaches an extra claim to identity tokens issued by this provider.
    pub fn set_claim(&self, key: &str, value: Value) {
        self.extra_claims.lock().unwrap().insert(key.to_owned(), value);
    }
}

async fn discovery(State(provider): State<Provider>) -> Json<Value> {
    provider.discovery_hits.fetch_add(1, Ordering::SeqCst);
    let base = &provider.base;
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": provider.listed,
    }))
}

/// The provider's signing keys, fixed so that no test generates a key. They sign only test tokens,
/// so committing them is safe.
struct Keys {
    /// Signs every token initially, as `k1`.
    rsa: CoreRsaPrivateSigningKey,
    /// Signs tokens after `rotate_key()`, published as `k2`.
    rotated_rsa: CoreRsaPrivateSigningKey,
    /// Signs the tokens spoiled with [`Spoil::OtherKey`]; never published.
    other_rsa: CoreRsaPrivateSigningKey,
}

impl Keys {
    fn load() -> Keys {
        let rsa =
            |pem, kid: &str| CoreRsaPrivateSigningKey::from_pem(pem, Some(JsonWebKeyId::new(kid.into()))).unwrap();
        Keys {
            rsa: rsa(include_str!("rsa_test_key.pem"), "k1"),
            rotated_rsa: rsa(include_str!("other_rsa_test_key.pem"), "k2"),
            other_rsa: rsa(include_str!("other_rsa_test_key.pem"), "k1"),
        }
    }
}

async fn jwks(State(provider): State<Provider>) -> Json<Value> {
    // No `alg` on the key: it then checks an RS512 token as well as an RS256 one, so only the
    // console's own algorithm check refuses the first.
    let active = if provider.rotated.load(Ordering::SeqCst) { &provider.keys.rotated_rsa } else { &provider.keys.rsa };
    let keys = [active.as_verification_key()];
    Json(json!({ "keys": keys }))
}

/// Signs in whoever is next at once, and sends the browser back with a code.
async fn authorize(State(provider): State<Provider>, Query(query): Query<HashMap<String, String>>) -> Redirect {
    assert_eq!(query["code_challenge_method"], "S256", "the console must use PKCE with S256");
    let prompt = query.get("prompt").map(String::as_str);
    assert_eq!(prompt, Some("select_account"), "the console must ask the provider for its account chooser");
    let code = format!("code-{}", uuid::Uuid::new_v4());
    provider.pending.lock().unwrap().insert(code.clone(), (query["code_challenge"].clone(), query["nonce"].clone()));
    Redirect::to(&format!("{}?code={code}&state={}", query["redirect_uri"], query["state"]))
}

async fn token(
    State(provider): State<Provider>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    provider.token_hits.fetch_add(1, Ordering::SeqCst);
    let (challenge, nonce) = provider
        .pending
        .lock()
        .unwrap()
        .remove(&form["code"])
        .ok_or((axum::http::StatusCode::BAD_REQUEST, "unknown code".into()))?;
    let derived = URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
    if derived != challenge {
        return Err((axum::http::StatusCode::BAD_REQUEST, "PKCE verifier does not match".into()));
    }
    let email = provider.next_email.lock().unwrap().clone();
    let spoil = provider.next_spoil.lock().unwrap().take();
    // The provider has not checked an address that starts with "unverified".
    let verified = !email.starts_with("unverified");
    let now = jiff::Timestamp::now().as_second();
    let mut claims = json!({
        "iss": provider.base, "sub": format!("subject-{email}"), "aud": "console", "iat": now, "exp": now + 300,
        "nonce": nonce, "email": email, "email_verified": verified, "name": "Test Person", "groups": ["operators"],
    });
    for (key, value) in provider.extra_claims.lock().unwrap().clone() {
        claims.as_object_mut().unwrap().insert(key, value);
    }
    let mut algorithm = "RS256";
    match spoil {
        None | Some(Spoil::OtherKey) => {}
        Some(Spoil::Rs512) => algorithm = "RS512",
        Some(Spoil::OtherIssuer) => claims["iss"] = json!("https://other-issuer.example"),
        Some(Spoil::OtherAudience) => claims["aud"] = json!("another-client"),
        Some(Spoil::WrongNonce) => claims["nonce"] = json!("not-the-nonce-the-console-sent"),
        Some(Spoil::NoEmail) => {
            claims.as_object_mut().unwrap().remove("email");
        }
        Some(Spoil::Expired) => {
            claims["iat"] = json!(now - 7200);
            claims["exp"] = json!(now - 3600);
        }
    }
    let rotated = provider.rotated.load(Ordering::SeqCst);
    let kid = if rotated { "k2" } else { "k1" };
    let header = URL_SAFE_NO_PAD.encode(json!({ "alg": algorithm, "kid": kid, "typ": "JWT" }).to_string());
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signed = format!("{header}.{payload}");
    let message = signed.as_bytes();
    let keys = &provider.keys;
    let active = if rotated { &keys.rotated_rsa } else { &keys.rsa };
    let signature = match spoil {
        Some(Spoil::Rs512) => active.sign(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha512, message).unwrap(),
        Some(Spoil::OtherKey) => keys.other_rsa.sign(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256, message).unwrap(),
        _ => active.sign(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256, message).unwrap(),
    };
    let id_token = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature));
    Ok(Json(json!({ "access_token": "access", "token_type": "Bearer", "expires_in": 300, "id_token": id_token })))
}

/// The client secret the console is given.
const CLIENT_SECRET: &str = "secret";

async fn start_provider(listed: &[&str]) -> Provider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = Provider {
        base,
        keys: Arc::new(Keys::load()),
        rotated: Arc::new(AtomicBool::new(false)),
        discovery_hits: Arc::default(),
        token_hits: Arc::default(),
        next_email: Arc::new(Mutex::new(String::new())),
        next_spoil: Arc::default(),
        extra_claims: Arc::default(),
        listed: listed.iter().map(|algorithm| (*algorithm).to_owned()).collect(),
        pending: Arc::default(),
    };
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(provider.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    provider
}

/// Who may sign in, as the console's variables, unless a test says otherwise.
pub const BY_DOMAIN: &[(&str, &str)] = &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com")];

/// The server of the test product serving the console, with people signing in through the
/// fake provider. It logs at `info` to a file, and keeps its cookie key so a test can make cookies
/// as it would.
pub struct ConsoleUnderTest {
    app: support::App,
    pub base: String,
    database_url: String,
    /// The console's variables, all but the cookie key.
    variables: Vec<(String, String)>,
    /// The 64 bytes of the cookie key, given to the server in base64 as `DOWNBEAT_COOKIE_KEY`.
    pub cookie_key: Vec<u8>,
}

impl ConsoleUnderTest {
    /// `session` with these `issued_at` and `last_used_at`, sealed with the console's key as a
    /// session cookie (`name=value`).
    pub fn reseal(&self, session: &Value, issued_at: i64, last_used_at: i64) -> String {
        let mut changed = session.clone();
        changed["issued_at"] = json!(issued_at);
        changed["last_used_at"] = json!(last_used_at);
        seal(&self.cookie_key, SESSION, &changed)
    }

    /// Everything the server has logged so far.
    pub fn log(&self) -> String {
        self.app.log()
    }

    /// Starts another server with the same console settings and this cookie key (unset when
    /// `None`), expecting it to refuse to start; returns what it wrote.
    pub fn refusal(&self, cookie_key: Option<&str>) -> String {
        refused_start(&self.variables, &self.database_url, cookie_key)
    }
}

/// Starts a server with these console variables and cookie key (unset when `None`), expecting it to
/// refuse to start; returns what it wrote.
fn refused_start(variables: &[(String, String)], database_url: &str, cookie_key: Option<&str>) -> String {
    let listen = format!("127.0.0.1:{}", support::free_port());
    let mut env: Vec<(&str, &str)> = variables.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    env.extend([("DOWNBEAT_LISTEN", listen.as_str()), ("DOWNBEAT_DATABASE_URL", database_url)]);
    env.extend(cookie_key.map(|key| ("DOWNBEAT_COOKIE_KEY", key)));
    let output = support::run_app(&["server"], &env);
    assert!(!output.succeeded(), "{}", output.stderr);
    output.stderr
}

/// Starts a server whose provider's discovery document lists these signature algorithms,
/// expecting it to refuse to start; returns what it wrote.
pub async fn refusal_listing(database: &Database, listed: &[&str]) -> String {
    let provider = start_provider(listed).await;
    let public_url = format!("http://127.0.0.1:{}", support::free_port());
    let variables = console_variables(&provider, &public_url, BY_DOMAIN);
    let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
    let database_url = database.url.clone();
    // The server discovers the provider, which answers on this runtime, so wait elsewhere.
    tokio::task::spawn_blocking(move || refused_start(&variables, &database_url, Some(&key))).await.unwrap()
}

/// Starts a server with these console settings, expecting it to refuse to start; returns what it
/// wrote.
pub async fn refusal_with(database: &Database, who_may_sign_in: &[(&str, &str)]) -> String {
    let provider = start_provider(&["RS256"]).await;
    let public_url = format!("http://127.0.0.1:{}", support::free_port());
    let variables = console_variables(&provider, &public_url, who_may_sign_in);
    let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
    let database_url = database.url.clone();
    tokio::task::spawn_blocking(move || refused_start(&variables, &database_url, Some(&key))).await.unwrap()
}

/// Starts another server against the same `provider` and `database`, optionally reusing a
/// `cookie_key` and passing extra environment variables.
pub async fn start_with(
    database: &Database,
    provider: &Provider,
    who_may_sign_in: &[(&str, &str)],
    extra_env: &[(&str, &str)],
    cookie_key: Option<&[u8]>,
) -> ConsoleUnderTest {
    let port = support::free_port();
    let base = format!("http://127.0.0.1:{port}");
    let variables = console_variables(provider, &base, who_may_sign_in);
    let cookie_key: Vec<u8> = match cookie_key {
        Some(existing) => existing.to_vec(),
        None => (0..4).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect(),
    };
    let key = base64::engine::general_purpose::STANDARD.encode(&cookie_key);
    let address = format!("127.0.0.1:{port}");
    let mut env: Vec<(&str, &str)> = variables.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    env.extend([
        ("DOWNBEAT_COOKIE_KEY", key.as_str()),
        ("DOWNBEAT_QUEUES", "default=2"),
        ("DOWNBEAT_LISTEN", &address),
    ]);
    env.extend_from_slice(extra_env);
    let app = support::App::logging_with_env(database, &["server", "worker"], ScheduleGroup::Base, &env);
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the server did not come up:\n{}", app.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    ConsoleUnderTest { app, base, database_url: database.url.clone(), variables, cookie_key }
}

/// The console's variables for a server at `public_url` signing in through this provider, all
/// but the cookie key.
fn console_variables(provider: &Provider, public_url: &str, who_may_sign_in: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut variables: Vec<(String, String)> = vec![
        ("DOWNBEAT_CONSOLE_URL".into(), public_url.into()),
        ("DOWNBEAT_OIDC_ISSUER".into(), provider.base.clone()),
        ("DOWNBEAT_OIDC_CLIENT_ID".into(), "console".into()),
        ("DOWNBEAT_OIDC_CLIENT_SECRET".into(), CLIENT_SECRET.into()),
    ];
    variables.extend(who_may_sign_in.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    variables
}

/// The server serving the console, the fake provider, with `who_may_sign_in` as the
/// console's allowed domains and groups variables.
pub async fn setup(database: &Database, who_may_sign_in: &[(&str, &str)]) -> (Provider, ConsoleUnderTest) {
    start(database, who_may_sign_in, &["RS256"], None).await
}

/// The same, with a provider whose discovery document lists these signature algorithms (it still
/// signs with RS256).
pub async fn setup_listing(
    database: &Database,
    who_may_sign_in: &[(&str, &str)],
    listed: &[&str],
) -> (Provider, ConsoleUnderTest) {
    start(database, who_may_sign_in, listed, None).await
}

/// The same as `setup`, with `DOWNBEAT_CONSOLE_URL` set to this instead of its own address.
pub async fn setup_at(database: &Database, public_url: &str) -> (Provider, ConsoleUnderTest) {
    start(database, BY_DOMAIN, &["RS256"], Some(public_url)).await
}

async fn start(
    database: &Database,
    who_may_sign_in: &[(&str, &str)],
    listed: &[&str],
    public_url: Option<&str>,
) -> (Provider, ConsoleUnderTest) {
    let provider = start_provider(listed).await;
    let port = support::free_port();
    let base = format!("http://127.0.0.1:{port}");
    let variables = console_variables(&provider, public_url.unwrap_or(&base), who_may_sign_in);
    // Four random UUIDs make the 64 bytes; a test key needs no better randomness.
    let cookie_key: Vec<u8> = (0..4).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect();
    let key = base64::engine::general_purpose::STANDARD.encode(&cookie_key);
    let address = format!("127.0.0.1:{port}");
    let mut env: Vec<(&str, &str)> = variables.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    env.extend([
        ("DOWNBEAT_COOKIE_KEY", key.as_str()),
        ("DOWNBEAT_QUEUES", "default=2"),
        ("DOWNBEAT_LISTEN", &address),
    ]);
    let app = support::App::logging_with_env(database, &["server", "worker"], ScheduleGroup::Base, &env);
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the server did not come up:\n{}", app.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let console = ConsoleUnderTest { app, base, database_url: database.url.clone(), variables, cookie_key };
    (provider, console)
}

/// Starts a sign-in as the sign-in page's button does, asking to come back to `return_to`: the one sign-in cookie the
/// console sets, whole, and the provider's authorize URL it redirects to.
pub async fn begin_sign_in(base: &str, return_to: &str) -> (String, String) {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let to_provider = http.get(format!("{base}/auth/start?return={return_to}")).send().await.unwrap();
    let [pending] = sign_in_cookies(to_provider.headers()).try_into().unwrap();
    let authorize = to_provider.headers()["location"].to_str().unwrap().to_owned();
    (pending, authorize)
}

/// Follows the sign-in redirects by hand, asking to come back to `return_to`, and returns where
/// the console sent the browser and the session cookie, or the refusal's status. A refusal must
/// set no session cookie.
pub async fn sign_in_returning_to(base: &str, return_to: &str) -> Result<(String, String), u16> {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let login = reqwest::Url::parse_with_params(&format!("{base}/auth/start"), [("return", return_to)]).unwrap();
    let to_provider = http.get(login).send().await.unwrap();
    let pending = sign_in_cookies(to_provider.headers());
    let pending = pending.first().expect("the console remembers the sign-in in a cookie");
    let pending = pending.split(';').next().unwrap().to_owned();
    let authorize = to_provider.headers()["location"].to_str().unwrap().to_owned();
    let back = http.get(&authorize).send().await.unwrap();
    let callback = back.headers()["location"].to_str().unwrap().to_owned();
    let signed_in = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    let session = set_cookies(&signed_in, SESSION);
    if !signed_in.status().is_redirection() {
        assert!(session.is_empty(), "a refused sign-in set a session: {session:?}");
        return Err(signed_in.status().as_u16());
    }
    let location = signed_in.headers()["location"].to_str().unwrap().to_owned();
    let [cookie] = session.as_slice() else { panic!("one session cookie, not {session:?}") };
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax") && cookie.contains("Path=/"), "{cookie}");
    assert!(!cookie.contains("Secure"), "a console at a plain http address on this machine: {cookie}");
    Ok((location, cookie.split(';').next().unwrap().to_owned()))
}

/// Signs in whoever the provider has next and returns the session cookie, or the refusal's status.
pub async fn sign_in(base: &str) -> Result<String, u16> {
    let (location, cookie) = sign_in_returning_to(base, "/runs").await?;
    assert_eq!(location, "/runs");
    Ok(cookie)
}
