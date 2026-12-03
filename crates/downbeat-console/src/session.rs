//! Sessions, kept only in cookies. Signing in, which starts one, is in `sign_in.rs`.
//!
//! A session is the `downbeat_session` cookie, which scripts cannot read, sent only over HTTPS and
//! never on requests from other sites. It and the sign-in cookie are encrypted and authenticated
//! with the console's cookie key, so a browser can neither read nor change them, and the console
//! stores nothing: a session ends when its times run out or the browser drops it.

use std::sync::Arc;

use axum::extract::{Request, State as Extract};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cookie::{Cookie, CookieJar, Key, SameSite};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::State;
use crate::error::ApiFailure;

const SESSION: &str = "downbeat_session";
/// How old, in seconds, a session's `last_used_at` may get before a request sends the cookie again.
const RENEW_AFTER: i64 = 60;

/// Who is signed in.
#[derive(Debug, Clone)]
pub(crate) struct Person {
    pub(crate) email: String,
    pub(crate) name: String,
    /// The provider's groups at sign-in that some grant names.
    pub(crate) groups: Vec<String>,
}

/// The signed-in person and their session's CSRF token, put on every API request.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub(crate) person: Person,
    pub(crate) csrf_token: String,
}

/// What the session cookie holds. Times are Unix seconds.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionCookie {
    pub(crate) email: String,
    pub(crate) name: String,
    pub(crate) groups: Vec<String>,
    pub(crate) csrf_token: String,
    pub(crate) issued_at: i64,
    pub(crate) last_used_at: i64,
}

pub(crate) fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The cookie `name` from the request, opened with the key; `None` when it is missing, changed,
/// sealed with another key or as another cookie, or not what this console writes.
pub(crate) fn opened<T: DeserializeOwned>(key: &Key, headers: &HeaderMap, name: &str) -> Option<T> {
    let mut jar = CookieJar::new();
    for value in headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()) {
        for cookie in Cookie::split_parse(value.to_owned()).flatten() {
            jar.add_original(cookie);
        }
    }
    let cookie = jar.private(key).get(name)?;
    serde_json::from_str(cookie.value()).ok()
}

/// A `Set-Cookie` value: `value` as JSON, encrypted with the key under the cookie's name.
pub(crate) fn sealed(
    key: &Key,
    name: &'static str,
    path: &'static str,
    same_site: SameSite,
    max_age: i64,
    value: &impl Serialize,
) -> HeaderValue {
    let json = serde_json::to_string(value).expect("a cookie's fields serialise");
    let mut jar = CookieJar::new();
    jar.private_mut(key).add(
        attributes(Cookie::build((name, json)), path, same_site).max_age(cookie::time::Duration::seconds(max_age)),
    );
    let cookie = jar.get(name).expect("the cookie just added");
    HeaderValue::from_str(&cookie.to_string()).expect("a valid cookie")
}

/// A `Set-Cookie` value that removes the cookie.
pub(crate) fn removal(name: &'static str, path: &'static str, same_site: SameSite) -> HeaderValue {
    let cookie = attributes(Cookie::build((name, "")), path, same_site).removal().build();
    HeaderValue::from_str(&cookie.to_string()).expect("a valid cookie")
}

fn attributes(
    cookie: cookie::CookieBuilder<'static>,
    path: &'static str,
    same_site: SameSite,
) -> cookie::CookieBuilder<'static> {
    cookie.path(path).http_only(true).secure(true).same_site(same_site)
}

pub(crate) fn session_cookie(state: &State, session: &SessionCookie) -> HeaderValue {
    let absolute = seconds(state.config.session_absolute);
    let max_age = absolute.saturating_sub(now().saturating_sub(session.issued_at));
    sealed(&state.cookie_key, SESSION, "/", SameSite::Strict, max_age, session)
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// `POST /auth/logout`: tells the browser to drop the session, when the request carries its CSRF
/// token. A copy of the cookie kept elsewhere stays valid until it expires.
pub(crate) async fn logout(Extract(state): Extract<State>, headers: HeaderMap) -> Response {
    if let Some(session) = opened::<SessionCookie>(&state.cookie_key, &headers, SESSION) {
        let csrf = headers.get("x-csrf-token").and_then(|value| value.to_str().ok());
        if csrf != Some(session.csrf_token.as_str()) {
            return ApiFailure::forbidden("signing out needs this session's CSRF token").into_response();
        }
        tracing::info!(actor = session.email, action = "sign_out", "signed out");
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(header::SET_COOKIE, removal(SESSION, "/", SameSite::Strict));
    response
}

/// Puts the signed-in person on every `/api` request, checks the CSRF token on every request that
/// changes something, and sends the session again when its `last_used_at` is a minute old, so the
/// idle limit counts from the last use.
pub(crate) async fn require(Extract(state): Extract<State>, mut request: Request, next: Next) -> Response {
    let (session, renewed) = match authenticate(&state, request.headers()) {
        Ok(found) => found,
        Err(failure) => return failure.into_response(),
    };
    if request.method() != Method::GET {
        let sent = request.headers().get("x-csrf-token").and_then(|value| value.to_str().ok());
        if sent != Some(session.csrf_token.as_str()) {
            return ApiFailure::forbidden("the request is missing this session's CSRF token").into_response();
        }
    }
    request.extensions_mut().insert(Arc::new(session));
    let mut response = next.run(request).await;
    if let Some(cookie) = renewed {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn authenticate(state: &State, headers: &HeaderMap) -> Result<(Session, Option<HeaderValue>), ApiFailure> {
    if state.config.local {
        let person = Person { email: "local@localhost".to_owned(), name: "Local".to_owned(), groups: Vec::new() };
        return Ok((Session { person, csrf_token: state.local_csrf.clone() }, None));
    }
    let sent = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| Cookie::split_parse(value).flatten().any(|cookie| cookie.name() == SESSION));
    if !sent {
        return Err(ApiFailure::unauthorized("sign in first"));
    }
    let now = now();
    let mut session = opened::<SessionCookie>(&state.cookie_key, headers, SESSION)
        .filter(|session| {
            now - session.issued_at < seconds(state.config.session_absolute)
                && now - session.last_used_at < seconds(state.config.session_idle)
        })
        .ok_or_else(|| ApiFailure::unauthorized("the session has ended; sign in again"))?;
    let renewed = (now - session.last_used_at >= RENEW_AFTER).then(|| {
        session.last_used_at = now;
        session_cookie(state, &session)
    });
    let person = Person { email: session.email, name: session.name, groups: session.groups };
    Ok((Session { person, csrf_token: session.csrf_token }, renewed))
}
