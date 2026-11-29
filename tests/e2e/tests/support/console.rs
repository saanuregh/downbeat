//! Helpers for the console tests: signing someone in, and opening and sealing the console's
//! encrypted cookies with its key, as the console does.

use cookie::{Cookie, CookieJar, Key};
use serde_json::Value;

use crate::fake_provider::{Provider, sign_in};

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
