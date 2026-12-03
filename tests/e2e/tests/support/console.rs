//! Helpers for the console tests: the console running in front of a scheduler, signing someone in,
//! and opening and sealing the console's encrypted cookies with its key, as the console does.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use cookie::{Cookie, CookieJar, Key};
use serde_json::Value;

use super::{SOON, free_port};
use crate::fake_provider::{Provider, sign_in};

/// The console binary `mise-tasks/test-rust` builds, in the nearest folder above the test's own
/// executable that holds it: how deep test executables sit depends on the Cargo version.
pub fn console_binary() -> std::path::PathBuf {
    let test = std::env::current_exe().unwrap();
    test.ancestors()
        .map(|folder| folder.join("downbeat-console"))
        .find(|path| path.is_file())
        .expect("the console binary is built; run the tests with mise-tasks/test-rust")
}

/// A running console process, stopped when dropped.
pub struct Console(pub Child);

impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A console in `--local` mode in front of the scheduler at `scheduler` (`host:port`), once it
/// answers. It stops when this is dropped.
pub struct LocalConsole {
    pub base: String,
    pub port: u16,
    _process: Console,
}

pub async fn local_console(scheduler: &str) -> LocalConsole {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let process = Command::new(console_binary())
        .args(["--local", "--scheduler", &format!("http://{scheduler}"), "--listen", &format!("127.0.0.1:{port}")])
        .env_remove("DOWNBEAT_CONSOLE_DATABASE_URL")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .spawn()
        .expect("the console starts");
    let console = LocalConsole { base, port, _process: Console(process) };
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{}/api/me", console.base)).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the console did not come up");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    console
}

/// Signs in this person and returns their cookie and CSRF token.
pub async fn signed_in(provider: &Provider, base: &str, email: &str) -> (String, String) {
    *provider.next_email.lock().unwrap() = email.into();
    let cookie = sign_in(base).await.unwrap();
    let me: Value = reqwest::Client::new()
        .get(format!("{base}/api/me"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (cookie, me["csrf_token"].as_str().unwrap().to_owned())
}

/// What an encrypted cookie (`name=value`) holds, or `None` when this key does not open it.
pub fn open(key: &[u8], pair: &str) -> Option<Value> {
    let mut jar = CookieJar::new();
    let cookie = Cookie::parse(pair.to_owned()).ok()?;
    let name = cookie.name().to_owned();
    jar.add_original(cookie);
    let opened = jar.private(&Key::from(key)).get(&name)?;
    serde_json::from_str(opened.value()).ok()
}

/// `value` encrypted with this key as the cookie `name`, as `name=value` for a `cookie` header.
pub fn seal(key: &[u8], name: &str, value: &Value) -> String {
    let mut jar = CookieJar::new();
    jar.private_mut(&Key::from(key)).add(Cookie::new(name.to_owned(), value.to_string()));
    let sealed = jar.get(name).unwrap();
    format!("{}={}", sealed.name(), sealed.value())
}

/// The `Set-Cookie` headers of a response for the cookie `name`, whole.
pub fn set_cookies(response: &reqwest::Response, name: &str) -> Vec<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter(|value| value.starts_with(&format!("{name}=")))
        .map(str::to_owned)
        .collect()
}
