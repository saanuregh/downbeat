//! A small fake OpenID Connect provider that checks PKCE and signs identity tokens with Ed25519,
//! and the console configured to sign people in through it.

#![allow(dead_code, unreachable_pub)]

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Query, State};
use axum::response::Redirect;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::console::set_cookies;
use crate::support::{self, Console, Database, SOON, console_binary};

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
    key: SigningKey,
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

async fn jwks(State(provider): State<Provider>) -> Json<Value> {
    let x = URL_SAFE_NO_PAD.encode(provider.key.verifying_key().as_bytes());
    // No `alg` on the key: which algorithms count is then decided only by the discovery document's
    // list, which is what the console must check.
    Json(json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "x": x, "kid": "k1", "use": "sig" }] }))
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
    let mut key = provider.key.clone();
    let mut algorithm = "EdDSA";
    match spoil {
        None => {}
        Some(Spoil::SharedSecret) => algorithm = "HS256",
        Some(Spoil::OtherKey) => key = SigningKey::from_bytes(&[9; 32]),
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
    let header = URL_SAFE_NO_PAD.encode(json!({ "alg": algorithm, "kid": "k1", "typ": "JWT" }).to_string());
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signed = format!("{header}.{payload}");
    let signature = match spoil {
        Some(Spoil::SharedSecret) => hmac_sha256(CLIENT_SECRET.as_bytes(), signed.as_bytes()).to_vec(),
        _ => key.sign(signed.as_bytes()).to_bytes().to_vec(),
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
        key: SigningKey::from_bytes(&[7; 32]),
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

/// Who may sign in, unless a test says otherwise.
pub const BY_DOMAIN: &str = r#"allowed_domains = ["example.com"]"#;

/// The requests the console sent to the scheduler, in order: each as `METHOD /path` and the bearer
/// token it carried.
pub type SchedulerTraffic = Arc<Mutex<Vec<(String, String)>>>;

#[derive(Clone)]
struct Relay {
    target: String,
    http: reqwest::Client,
    seen: SchedulerTraffic,
}

/// Passes a request on to the scheduler unchanged, noting its method and path.
async fn relay(State(relay): State<Relay>, request: axum::extract::Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 16 << 20).await.unwrap();
    let request_line = format!("{} {}", parts.method, parts.uri.path());
    let bearer = parts
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_owned();
    relay.seen.lock().unwrap().push((request_line, bearer));
    let path = parts.uri.path_and_query().map_or_default(|path| path.as_str().to_owned());
    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap();
    let mut forwarded = relay.http.request(method, format!("{}{path}", relay.target));
    for (name, value) in &parts.headers {
        if !matches!(name.as_str(), "host" | "content-length" | "transfer-encoding") {
            forwarded = forwarded.header(name.as_str(), value.as_bytes());
        }
    }
    let answer = forwarded.body(body.to_vec()).send().await.unwrap();
    let status = axum::http::StatusCode::from_u16(answer.status().as_u16()).unwrap();
    let content_type = answer
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let bytes = answer.bytes().await.unwrap();
    (status, [(axum::http::header::CONTENT_TYPE, content_type)], bytes.to_vec()).into_response()
}

/// A relay in front of the scheduler at `target`; returns its base URL and what passed through it.
async fn start_relay(target: String, seen: SchedulerTraffic) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Relay { target, http: reqwest::Client::new(), seen };
    let app = Router::new().fallback(relay).with_state(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// The scheduler trusting the console's key, the fake provider, and the console configured for both,
/// with `who_may_sign_in` as the `[sign_in]` section's rules and no grants.
pub async fn setup(database: &Database, who_may_sign_in: &str) -> (support::App, Provider, ConsoleUnderTest, String) {
    setup_granting(database, who_may_sign_in, "").await
}

/// The same, with these `[[grant]]` tables in the console's configuration.
pub async fn setup_granting(
    database: &Database,
    who_may_sign_in: &str,
    grants: &str,
) -> (support::App, Provider, ConsoleUnderTest, String) {
    let (app, provider, console, base, ..) = start(database, who_may_sign_in, grants, &["EdDSA"], false).await;
    (app, provider, console, base)
}

/// The same, with a provider whose discovery document lists these signature algorithms (it still
/// signs with EdDSA).
pub async fn setup_listing(
    database: &Database,
    who_may_sign_in: &str,
    listed: &[&str],
) -> (support::App, Provider, ConsoleUnderTest, String) {
    let (app, provider, console, base, ..) = start(database, who_may_sign_in, "", listed, false).await;
    (app, provider, console, base)
}

/// The same as `setup_granting`, with the console reaching the scheduler through a relay that notes
/// every request it sends, with its token.
pub async fn setup_counting(
    database: &Database,
    who_may_sign_in: &str,
    grants: &str,
) -> (support::App, Provider, ConsoleUnderTest, String, SchedulerTraffic) {
    start(database, who_may_sign_in, grants, &["EdDSA"], true).await
}

/// The console process signing people in through the fake provider, stopped when dropped. It logs
/// at `info` to a file, and keeps its configuration and cookie key so a test can restart it with
/// other grants, read what it logged, and make cookies as it would.
pub struct ConsoleUnderTest {
    process: Option<Console>,
    pub base: String,
    /// The configuration without its grants.
    config: String,
    config_file: std::path::PathBuf,
    log_file: std::path::PathBuf,
    /// The 64 bytes of the cookie key, given to the console in base64 as `TEST_COOKIE_KEY`.
    pub cookie_key: Vec<u8>,
}

impl ConsoleUnderTest {
    /// Starts the console with these environment variables set, or left unset when `None`.
    fn spawn(&self, cookie_key: Option<&str>) -> std::process::Child {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(&self.log_file).unwrap();
        let mut command = Command::new(console_binary());
        command
            .args(["--config", &self.config_file.display().to_string()])
            .env_remove("DOWNBEAT_CONSOLE_DATABASE_URL")
            .env("TEST_CLIENT_SECRET", CLIENT_SECRET)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stderr(log);
        match cookie_key {
            Some(key) => command.env("TEST_COOKIE_KEY", key),
            None => command.env_remove("TEST_COOKIE_KEY"),
        };
        command.spawn().unwrap()
    }

    async fn up(&mut self) {
        let key = base64::engine::general_purpose::STANDARD.encode(&self.cookie_key);
        self.process = Some(Console(self.spawn(Some(&key))));
        let deadline = tokio::time::Instant::now() + SOON;
        while reqwest::get(format!("{}/api/me", self.base)).await.is_err() {
            assert!(tokio::time::Instant::now() < deadline, "the console did not come up:\n{}", self.log());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    fn write_config(&self, grants: &str) {
        std::fs::write(&self.config_file, format!("{}\n{grants}", self.config)).unwrap();
    }

    /// Stops the console and starts it again, with the same key, on these grants instead.
    pub async fn restart(&mut self, grants: &str) {
        self.process = None;
        self.write_config(grants);
        self.up().await;
    }

    /// Starts the console on these grants with this cookie key variable, expecting it to refuse to
    /// start; returns what it logged.
    pub async fn refusal(&mut self, grants: &str, cookie_key: Option<&str>) -> String {
        self.process = None;
        self.write_config(grants);
        let mut process = self.spawn(cookie_key);
        let deadline = std::time::Instant::now() + SOON;
        let status = loop {
            if let Some(status) = process.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = process.kill();
                panic!("the console started:\n{}", self.log());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(!status.success());
        self.log()
    }

    /// Everything the console has logged so far, across restarts.
    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log_file).unwrap_or_default()
    }
}

async fn start(
    database: &Database,
    who_may_sign_in: &str,
    grants: &str,
    listed: &[&str],
    counting: bool,
) -> (support::App, Provider, ConsoleUnderTest, String, SchedulerTraffic) {
    let key = downbeat_client::PrivateKey::generate();
    let key_file = std::env::temp_dir().join(format!("console-{}.pem", uuid::Uuid::new_v4()));
    std::fs::write(&key_file, key.to_pem()).unwrap();
    let callers = format!(
        "audience = \"test\"\n[[caller]]\nname = \"console\"\nkeys = [\"{}\"]\nmax_scope = \"administer\"\nacts_for_people = true\n",
        key.public().to_base64()
    );
    let (app, scheduler) = support::with_callers(database, &callers).await;
    let seen = SchedulerTraffic::default();
    let scheduler = if counting { start_relay(scheduler, seen.clone()).await } else { scheduler };
    let provider = start_provider(listed).await;

    let port = support::free_port();
    let base = format!("http://127.0.0.1:{port}");
    let config = format!(
        r#"listen = "127.0.0.1:{port}"
public_url = "{base}"
first_administrators = ["boss@example.com"]
cookie_key_env = "TEST_COOKIE_KEY"

[sign_in]
issuer = "{issuer}"
client_id = "console"
client_secret_env = "TEST_CLIENT_SECRET"
{who_may_sign_in}

[[scheduler]]
name = "test"
url = "{scheduler}"
audience = "test"
key_file = "{key}"
"#,
        issuer = provider.base,
        key = key_file.display(),
    );
    let id = uuid::Uuid::new_v4();
    // Four random UUIDs make the 64 bytes; a test key needs no better randomness.
    let cookie_key: Vec<u8> = (0..4).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect();
    let mut console = ConsoleUnderTest {
        process: None,
        base: base.clone(),
        config,
        config_file: std::env::temp_dir().join(format!("console-{id}.toml")),
        log_file: std::env::temp_dir().join(format!("console-{id}.log")),
        cookie_key,
    };
    console.write_config(grants);
    console.up().await;
    (app, provider, console, base, seen)
}

/// Follows the sign-in redirects by hand, asking to come back to `return_to`, and returns where
/// the console sent the browser and the session cookie, or the refusal's status. A refusal must
/// set no session cookie.
pub async fn sign_in_returning_to(base: &str, return_to: &str) -> Result<(String, String), u16> {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let login = reqwest::Url::parse_with_params(&format!("{base}/auth/login"), [("return", return_to)]).unwrap();
    let to_provider = http.get(login).send().await.unwrap();
    let pending = set_cookies(&to_provider, "downbeat_sign_in");
    let pending = pending.first().expect("the console remembers the sign-in in a cookie");
    let pending = pending.split(';').next().unwrap().to_owned();
    let authorize = to_provider.headers()["location"].to_str().unwrap().to_owned();
    let back = http.get(&authorize).send().await.unwrap();
    let callback = back.headers()["location"].to_str().unwrap().to_owned();
    let signed_in = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    let session = set_cookies(&signed_in, "downbeat_session");
    if !signed_in.status().is_redirection() {
        assert!(session.is_empty(), "a refused sign-in set a session: {session:?}");
        return Err(signed_in.status().as_u16());
    }
    let location = signed_in.headers()["location"].to_str().unwrap().to_owned();
    let [cookie] = session.as_slice() else { panic!("one session cookie, not {session:?}") };
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure") && cookie.contains("SameSite=Strict"), "{cookie}");
    Ok((location, cookie.split(';').next().unwrap().to_owned()))
}

/// Signs in whoever the provider has next and returns the session cookie, or the refusal's status.
pub async fn sign_in(base: &str) -> Result<String, u16> {
    let (location, cookie) = sign_in_returning_to(base, "/runs").await?;
    assert_eq!(location, "/runs");
    Ok(cookie)
}
