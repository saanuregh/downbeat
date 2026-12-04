//! Signing in to the console through a real OpenID Connect provider: Dex, run as a local process
//! with an in-memory store and one password user. Skipped unless `DOWNBEAT_TEST_DEX` names a Dex
//! binary, for example `$(nix build --no-link --print-out-paths nixpkgs#dex-oidc)/bin/dex`.

use crate::support;
use crate::support::console::{Console, set_cookies};

use base64::Engine;
use std::process::{Child, Command, Stdio};

use support::{Database, free_port};

/// Dex's example password hash: the password is "password".
const PASSWORD_HASH: &str = "$2a$10$2b2cU8CPhOTaGrs1HRQuAueS7JTT5ZHsHSzYiFPm1leZck7Mc8T4W";

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn a_person_signs_in_through_dex() {
    let Ok(dex) = std::env::var("DOWNBEAT_TEST_DEX") else {
        eprintln!("skipped: set DOWNBEAT_TEST_DEX to a Dex binary to run this test");
        return;
    };
    let database = Database::fresh().await;
    let (dex_port, console_port) = (free_port(), free_port());
    let console = format!("http://127.0.0.1:{console_port}");
    let (_dex, issuer) = start_dex(&dex, dex_port, &console).await;
    let _app = start_console(&database, console_port, &issuer).await;

    let session = sign_in(&console, dex_port).await;

    let page = Console::with_cookie(&console, &session).page("/runs").await;
    assert!(page.text("person").unwrap().starts_with("asha@example.com"), "{:?}", page.text("person"));
}

/// Dex with an in-memory store, one password user and the console as its client.
async fn start_dex(binary: &str, port: u16, console: &str) -> (Process, String) {
    let issuer = format!("http://127.0.0.1:{port}/dex");
    let config = format!(
        r#"issuer: {issuer}
storage:
  type: memory
web:
  http: 127.0.0.1:{port}
oauth2:
  skipApprovalScreen: true
enablePasswordDB: true
staticPasswords:
  - email: "asha@example.com"
    hash: "{PASSWORD_HASH}"
    username: "asha"
    userID: "08a8684b-db88-4b73-90a9-3cd1661f5466"
staticClients:
  - id: console
    name: downbeat console
    secret: console-secret
    redirectURIs: ["{console}/auth/callback"]
"#
    );
    let file = std::env::temp_dir().join(format!("dex-{}.yaml", uuid::Uuid::new_v4()));
    std::fs::write(&file, config).unwrap();
    let process = Process(
        Command::new(binary).arg("serve").arg(&file).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap(),
    );
    support::until_answers(&format!("{issuer}/.well-known/openid-configuration")).await;
    (process, issuer)
}

/// The scheduler of the test product serving the console, signing people in through Dex.
async fn start_console(database: &Database, port: u16, issuer: &str) -> support::App {
    let console = format!("http://127.0.0.1:{port}");
    let config = format!(
        r#"public_url = "{console}"
cookie_key_env = "TEST_COOKIE_KEY"

[sign_in]
issuer = "{issuer}"
client_id = "console"
client_secret_env = "TEST_CLIENT_SECRET"
allowed_domains = ["example.com"]
"#
    );
    let file = std::env::temp_dir().join(format!("console-{}.toml", uuid::Uuid::new_v4()));
    std::fs::write(&file, config).unwrap();
    let key = base64::engine::general_purpose::STANDARD.encode([5_u8; 64]);
    let listen = format!("127.0.0.1:{port}");
    let file = file.display().to_string();
    let app = support::App::with_env(
        database,
        &["scheduler", "--listen", &listen, "--console", &file],
        "test",
        &[("TEST_CLIENT_SECRET", "console-secret"), ("TEST_COOKIE_KEY", &key)],
    );
    support::until_answers(&format!("{console}/healthz")).await;
    app
}

/// The browser's part, by hand: to Dex, through its login form, and back to the console with a
/// code. Returns the session cookie.
async fn sign_in(console: &str, dex_port: u16) -> String {
    let http =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).cookie_store(true).build().unwrap();
    let absolute = |location: &str| -> String {
        match location {
            path if path.starts_with("/dex") => format!("http://127.0.0.1:{dex_port}{path}"),
            path if path.starts_with('/') => format!("{console}{path}"),
            url => url.to_owned(),
        }
    };
    let mut location = "/auth/login?return=/runs".to_owned();
    let mut session = None;
    for _ in 0..12 {
        if location == "/runs" {
            break;
        }
        let url = absolute(&location);
        let response = http.get(&url).send().await.unwrap();
        if let Some(cookie) = session_cookie(&response) {
            session = Some(cookie);
        }
        location = if response.status().is_redirection() {
            response.headers()["location"].to_str().unwrap().to_owned()
        } else {
            // Dex's login form: post the password user's credentials to it.
            assert!(response.text().await.unwrap().contains("password"), "expected Dex's login form at {url}");
            let posted =
                http.post(&url).form(&[("login", "asha@example.com"), ("password", "password")]).send().await.unwrap();
            assert!(posted.status().is_redirection(), "Dex refused the login: {}", posted.status());
            posted.headers()["location"].to_str().unwrap().to_owned()
        };
    }
    assert_eq!(location, "/runs", "the browser ends where it asked to go");
    session.expect("the console set a session after Dex signed the person in")
}

fn session_cookie(response: &reqwest::Response) -> Option<String> {
    let cookie = set_cookies(response, crate::fake_provider::SESSION).into_iter().next()?;
    Some(cookie.split(';').next().unwrap_or_default().to_owned())
}
