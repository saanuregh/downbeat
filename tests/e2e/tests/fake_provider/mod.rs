//! A small fake OpenID Connect provider that checks PKCE and signs identity tokens with RS256, and
//! the server serving the console configured to sign people in through it.

#![allow(dead_code, unreachable_pub)]

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Query, State};
use axum::response::Redirect;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{CoreEdDsaPrivateSigningKey, CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::console::set_cookies;
use crate::support::{self, Database, SOON};

/// The session cookie's name: the console's own address is plain http on this machine, so it
/// goes without `Secure` and the `__Host-` prefix.
pub const SESSION: &str = "downbeat_session";
/// The sign-in-in-progress cookie's name, likewise.
pub const SIGN_IN: &str = "downbeat_sign_in";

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
    /// Signed with HMAC-SHA256 under the client secret, which the console also knows.
    SharedSecret,
    /// Claims ES256 in its header, with a signature no key checks.
    Es256,
    /// Signed with EdDSA by the Ed25519 key the provider publishes.
    EdDsa,
    /// No `email` claim at all.
    NoEmail,
    /// A display name too long for a session cookie.
    LongName,
}

/// The fake provider's state: who signs in next, how their token is spoiled, and the sign-ins in
/// progress.
#[derive(Clone)]
pub struct Provider {
    pub base: String,
    keys: Arc<Keys>,
    pub next_email: Arc<Mutex<String>>,
    pub next_spoil: Arc<Mutex<Option<Spoil>>>,
    /// The signature algorithms the discovery document lists.
    listed: Vec<String>,
    pending: Arc<Mutex<HashMap<String, (String, String)>>>,
}

async fn discovery(State(provider): State<Provider>) -> Json<Value> {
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
    /// Signs every token, as `k1`.
    rsa: CoreRsaPrivateSigningKey,
    /// Signs the tokens spoiled with [`Spoil::OtherKey`]; never published.
    other_rsa: CoreRsaPrivateSigningKey,
    /// Signs the tokens spoiled with [`Spoil::EdDsa`], as `k2`.
    ed25519: CoreEdDsaPrivateSigningKey,
}

impl Keys {
    fn load() -> Keys {
        let rsa =
            |pem, kid: &str| CoreRsaPrivateSigningKey::from_pem(pem, Some(JsonWebKeyId::new(kid.into()))).unwrap();
        Keys {
            rsa: rsa(include_str!("rsa_test_key.pem"), "k1"),
            other_rsa: rsa(include_str!("other_rsa_test_key.pem"), "k1"),
            ed25519: CoreEdDsaPrivateSigningKey::from_ed25519_pem(
                include_str!("ed25519_test_key.pem"),
                Some(JsonWebKeyId::new("k2".into())),
            )
            .unwrap(),
        }
    }
}

async fn jwks(State(provider): State<Provider>) -> Json<Value> {
    // No `alg` on the keys: which algorithms count is then decided only by the discovery
    // document's list, which is what the console must check.
    let keys = [provider.keys.rsa.as_verification_key(), provider.keys.ed25519.as_verification_key()];
    Json(json!({ "keys": keys }))
}

/// Signs in whoever is next at once, and sends the browser back with a code.
async fn authorize(State(provider): State<Provider>, Query(query): Query<HashMap<String, String>>) -> Redirect {
    assert_eq!(query["code_challenge_method"], "S256", "the console must use PKCE with S256");
    let code = format!("code-{}", uuid::Uuid::new_v4());
    provider.pending.lock().unwrap().insert(code.clone(), (query["code_challenge"].clone(), query["nonce"].clone()));
    Redirect::to(&format!("{}?code={code}&state={}", query["redirect_uri"], query["state"]))
}

async fn token(
    State(provider): State<Provider>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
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
    let now = chrono::Utc::now().timestamp();
    let mut claims = json!({
        "iss": provider.base, "sub": format!("subject-{email}"), "aud": "console", "iat": now, "exp": now + 300,
        "nonce": nonce, "email": email, "email_verified": verified, "name": "Test Person", "groups": ["operators"],
    });
    let (mut algorithm, mut kid) = ("RS256", "k1");
    match spoil {
        None | Some(Spoil::OtherKey) => {}
        Some(Spoil::SharedSecret) => algorithm = "HS256",
        Some(Spoil::Es256) => algorithm = "ES256",
        Some(Spoil::EdDsa) => (algorithm, kid) = ("EdDSA", "k2"),
        Some(Spoil::OtherIssuer) => claims["iss"] = json!("https://other-issuer.example"),
        Some(Spoil::OtherAudience) => claims["aud"] = json!("another-client"),
        Some(Spoil::WrongNonce) => claims["nonce"] = json!("not-the-nonce-the-console-sent"),
        Some(Spoil::NoEmail) => {
            claims.as_object_mut().unwrap().remove("email");
        }
        Some(Spoil::LongName) => claims["name"] = json!("n".repeat(5000)),
        Some(Spoil::Expired) => {
            claims["iat"] = json!(now - 7200);
            claims["exp"] = json!(now - 3600);
        }
    }
    let header = URL_SAFE_NO_PAD.encode(json!({ "alg": algorithm, "kid": kid, "typ": "JWT" }).to_string());
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signed = format!("{header}.{payload}");
    let message = signed.as_bytes();
    let keys = &provider.keys;
    let signature = match spoil {
        Some(Spoil::SharedSecret) => hmac_sha256(CLIENT_SECRET.as_bytes(), message).to_vec(),
        Some(Spoil::Es256) => vec![1; 64],
        Some(Spoil::EdDsa) => keys.ed25519.sign(&CoreJwsSigningAlgorithm::EdDsa, message).unwrap(),
        Some(Spoil::OtherKey) => keys.other_rsa.sign(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256, message).unwrap(),
        _ => keys.rsa.sign(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256, message).unwrap(),
    };
    let id_token = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature));
    Ok(Json(json!({ "access_token": "access", "token_type": "Bearer", "expires_in": 300, "id_token": id_token })))
}

/// The client secret the console is given, and so the key a shared-secret token is signed with.
const CLIENT_SECRET: &str = "secret";

/// HMAC-SHA256 (RFC 2104), so a test can sign a token with a shared secret.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0_u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner_pad: Vec<u8> = block.iter().map(|byte| byte ^ 0x36).collect();
    let outer_pad: Vec<u8> = block.iter().map(|byte| byte ^ 0x5c).collect();
    let inner = Sha256::new().chain_update(&inner_pad).chain_update(message).finalize();
    Sha256::new().chain_update(&outer_pad).chain_update(inner).finalize().into()
}

async fn start_provider(listed: &[&str]) -> Provider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = Provider {
        base,
        keys: Arc::new(Keys::load()),
        next_email: Arc::new(Mutex::new(String::new())),
        next_spoil: Arc::default(),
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
    /// Everything the server has logged so far, without the colours it writes even to a file.
    pub fn log(&self) -> String {
        let log = std::fs::read_to_string(self.app.finished_dir.join("app.log")).unwrap_or_default();
        let mut plain = String::with_capacity(log.len());
        let mut rest = log.as_str();
        while let Some(start) = rest.find("\x1b[") {
            plain.push_str(&rest[..start]);
            rest = rest[start..].split_once('m').map_or("", |(_, after)| after);
        }
        plain.push_str(rest);
        plain
    }

    /// Starts another server with the same console settings and this cookie key (unset when
    /// `None`), expecting it to refuse to start; returns what it wrote.
    pub fn refusal(&self, cookie_key: Option<&str>) -> String {
        refused_start(&self.variables, &self.database_url, cookie_key, "the server started with a bad cookie key")
    }
}

/// Starts a server with these console variables and cookie key (unset when `None`), expecting it to
/// refuse to start; returns what it wrote.
fn refused_start(variables: &[(String, String)], database_url: &str, cookie_key: Option<&str>, stuck: &str) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    let listen = format!("127.0.0.1:{}", support::free_port());
    command
        .args(["server", "--listen", &listen])
        .envs(variables.iter().map(|(name, value)| (name, value)))
        .env("DOWNBEAT_DATABASE_URL", database_url)
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn");
    match cookie_key {
        Some(key) => command.env("DOWNBEAT_COOKIE_KEY", key),
        None => command.env_remove("DOWNBEAT_COOKIE_KEY"),
    };
    let (status, stderr) = support::run_to_exit(command, stuck);
    assert!(!status.success(), "{stderr}");
    stderr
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
    tokio::task::spawn_blocking(move || {
        refused_start(&variables, &database_url, Some(&key), "the server started with a provider it should refuse")
    })
    .await
    .unwrap()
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
    env.push(("DOWNBEAT_COOKIE_KEY", &key));
    let app = support::App::logging_with_env(
        database,
        &["server", "worker", "--queues", "default=2", "--listen", &address],
        "test",
        &env,
    );
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        let log = std::fs::read_to_string(app.finished_dir.join("app.log")).unwrap_or_default();
        assert!(tokio::time::Instant::now() < deadline, "the server did not come up:\n{log}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let console = ConsoleUnderTest { app, base, database_url: database.url.clone(), variables, cookie_key };
    (provider, console)
}

/// Follows the sign-in redirects by hand, asking to come back to `return_to`, and returns where
/// the console sent the browser and the session cookie, or the refusal's status. A refusal must
/// set no session cookie.
pub async fn sign_in_returning_to(base: &str, return_to: &str) -> Result<(String, String), u16> {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let login = reqwest::Url::parse_with_params(&format!("{base}/auth/sign-in"), [("return", return_to)]).unwrap();
    let to_provider = http.get(login).send().await.unwrap();
    let pending = set_cookies(&to_provider, SIGN_IN);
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
