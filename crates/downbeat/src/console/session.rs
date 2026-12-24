//! Sessions, kept only in cookies. Signing in, which starts one, is in `sign_in.rs`.
//!
//! A session is the `__Host-downbeat_session` cookie, which scripts cannot read, sent only over
//! HTTPS, never on requests other sites make (other than following a link), and only to this host.
//! It and the sign-in cookie are private cookies (encrypted and authenticated with the console's
//! cookie key via the `cookie` crate), under their own names, so a browser can neither read nor
//! change them, and the console stores nothing. A session ends when its times run out or the
//! browser drops it.
//!
//! When the public URL is plain `http` on this machine, the cookies go without `Secure`, and so
//! without the `__Host-` prefix, which needs it.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use cookie::{Cookie, CookieBuilder, CookieJar, SameSite};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::config::Config;
use super::forms::Fields;
use super::{Access, Console};
use crate::operations::Actor;

/// The session cookie's name, before any prefix.
pub(super) const SESSION: &str = "downbeat_session";
/// What starts the name of a sign-in-in-progress cookie, before any prefix; the sign-in's `state`
/// ends it, so sign-ins in two windows of one browser each have their own.
pub(super) const SIGN_IN: &str = "downbeat_sign_in_";
/// How old, in seconds, a session's `last_used_at` may get before a request sends the cookie again.
const RENEW_AFTER: i64 = 60;
/// The form field every POST to a console page carries the session's CSRF token in.
pub(crate) const CSRF_FIELD: &str = "csrf";
/// The stand-in person of `DOWNBEAT_LOCAL` mode.
pub(crate) const LOCAL_EMAIL: &str = "local@localhost";

const PARTIAL_HEADER: HeaderName = HeaderName::from_static("x-downbeat-partial");
const REDIRECT_HEADER: HeaderName = HeaderName::from_static("x-downbeat-redirect");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Who is signed in, for the page being answered.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub(crate) email: String,
    /// What every form this person posts must carry in its `csrf` field.
    pub(crate) csrf_token: String,
    /// False in `DOWNBEAT_LOCAL` mode, where there is nobody to sign out.
    pub(crate) signed_in: bool,
}

impl Session {
    /// The person as the operations' audit names them.
    pub(crate) fn actor(&self) -> Actor {
        Actor::Person { email: self.email.clone() }
    }
}

/// What the session cookie holds. Times are Unix seconds. Unknown fields are ignored, so a cookie
/// written by an older console, which also held the person's name and groups, still opens.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SessionCookie {
    pub(super) email: String,
    pub(super) csrf_token: String,
    pub(super) issued_at: i64,
    pub(super) last_used_at: i64,
}

/// A new random token, for CSRF.
pub(super) fn random_token() -> String {
    openidconnect::CsrfToken::new_random_len(32).secret().clone()
}

pub(super) fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// Whether `headers` came from a live-section refresh (`X-Downbeat-Partial: 1`).
pub(crate) fn is_partial(headers: &HeaderMap) -> bool {
    headers.get(&PARTIAL_HEADER).and_then(|value| value.to_str().ok()) == Some("1")
}

/// Constant-time check that a posted CSRF token matches the session's token.
pub(super) fn verify_csrf(sent: Option<&str>, expected: &str) -> bool {
    let Some(sent) = sent else {
        return false;
    };
    let (a, b) = (sent.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// The cookie `base` as this console names it: with the `__Host-` prefix unless its cookies go
/// without `Secure`.
fn cookie_name(config: &Config, base: &str) -> String {
    if config.loopback_http { base.to_owned() } else { format!("__Host-{base}") }
}

fn base_cookie(config: &Config, base: &str, value: String) -> CookieBuilder<'static> {
    Cookie::build((cookie_name(config, base), value))
        .path("/")
        .http_only(true)
        .secure(!config.loopback_http)
        .same_site(SameSite::Lax)
}

pub(super) fn read_jar(headers: &HeaderMap) -> CookieJar {
    let mut jar = CookieJar::new();
    for header in headers.get_all(header::COOKIE) {
        if let Ok(raw) = header.to_str() {
            for part in raw.split(';') {
                if let Ok(cookie) = Cookie::parse(part.trim().to_owned()) {
                    jar.add_original(cookie);
                }
            }
        }
    }
    jar
}

/// The cookie `base`, opened; `None` when it is missing, changed, sealed with another key or as
/// another cookie, or not what this console writes.
pub(super) fn open<T: DeserializeOwned>(headers: &HeaderMap, config: &Config, base: &str) -> Option<T> {
    let jar = read_jar(headers);
    let cookie = jar.private(&config.cookie_key).get(&cookie_name(config, base))?;
    serde_json::from_str(cookie.value()).ok()
}

/// The names, before any prefix, of the request's cookies that start with `base`.
pub(super) fn names_starting(headers: &HeaderMap, config: &Config, base: &str) -> Vec<String> {
    let start = cookie_name(config, base);
    let names = read_jar(headers);
    names.iter().filter_map(|cookie| Some(format!("{base}{}", cookie.name().strip_prefix(&start)?))).collect()
}

/// A `Set-Cookie` header sealing `value` into cookie `base` for `max_age` seconds.
pub(super) fn seal_header(config: &Config, base: &str, value: &impl Serialize, max_age: i64) -> HeaderValue {
    let json = serde_json::to_string(value).expect("a cookie's fields serialise");
    let cookie = base_cookie(config, base, json).max_age(cookie::time::Duration::seconds(max_age)).build();
    let mut jar = CookieJar::new();
    jar.private_mut(&config.cookie_key).add(cookie);
    let encoded = jar.delta().next().expect("added one cookie").to_string();
    HeaderValue::from_str(&encoded).expect("encoded cookie is a valid header value")
}

/// A `Set-Cookie` header telling the browser to drop the cookie `base`.
pub(super) fn remove_header(config: &Config, base: &str) -> HeaderValue {
    let mut removal = base_cookie(config, base, String::new()).build();
    removal.make_removal();
    HeaderValue::from_str(&removal.to_string()).expect("removal cookie is a valid header value")
}

/// A `Set-Cookie` header for `session`, lasting until its absolute limit.
pub(super) fn send_header(config: &Config, session: &SessionCookie) -> HeaderValue {
    let max_age = seconds(config.session_absolute).saturating_sub(now().saturating_sub(session.issued_at));
    seal_header(config, SESSION, session, max_age)
}

/// Defense-in-depth same-origin check on state-changing console requests (beside the CSRF token).
/// Modern browsers send `Sec-Fetch-Site` and/or `Origin` on POSTs; non-browser clients that omit
/// both still pass through to the mandatory CSRF token check.
fn same_origin_post(headers: &HeaderMap, expected_origin: Option<&str>) -> bool {
    if let Some(site) = headers.get(&SEC_FETCH_SITE) {
        let Ok(site) = site.to_str() else {
            return false;
        };
        if !matches!(site, "same-origin" | "none") {
            return false;
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let Ok(origin) = origin.to_str() else {
            return false;
        };
        let Some(expected) = expected_origin else {
            return false;
        };
        if !origin.eq_ignore_ascii_case(expected) {
            return false;
        }
    }
    true
}

/// The expected `Origin` header for a request to `console`: the configured public URL in OIDC mode,
/// or the normalized `http://<Host>` origin in `DOWNBEAT_LOCAL` mode (where `local_host_guard` has
/// validated `Host`, normalizing default port `:80` to match RFC 6454 `Origin`).
fn expected_origin(console: &Console, headers: &HeaderMap) -> Option<String> {
    match &console.access {
        Access::SignIn(provider) => Some(provider.config().public_origin()),
        Access::Local { .. } => headers.get(header::HOST).and_then(|value| value.to_str().ok()).map(|host| {
            let raw = format!("http://{host}");
            url::Url::parse(&raw).map_or(raw, |parsed| parsed.origin().ascii_serialization())
        }),
    }
}

/// Refuses cross-site POSTs with `403 Forbidden` when `Sec-Fetch-Site` or `Origin` fails.
pub(super) fn check_same_origin(console: &Console, headers: &HeaderMap) -> Result<(), Response> {
    let origin = expected_origin(console, headers);
    if same_origin_post(headers, origin.as_deref()) {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "cross-site form submissions are not allowed").into_response())
    }
}

/// Wraps every console page: finds who is signed in, or sends the browser to sign in and come
/// back (through `X-Downbeat-Redirect` for a live refresh); refuses a POST without same-origin
/// headers (when sent) or the session's CSRF token (parsing [`Fields`] once and attaching it to
/// extensions); and sends the session again on full requests when its `last_used_at` is a minute
/// old, so the idle limit counts from the last human use rather than background live refreshes.
pub(super) async fn signed_in(State(console): State<Arc<Console>>, request: Request, next: Next) -> Response {
    let (session, renewed_cookie) = match &console.access {
        Access::Local { csrf_token } => {
            (Session { email: LOCAL_EMAIL.to_owned(), csrf_token: csrf_token.clone(), signed_in: false }, None)
        }
        Access::SignIn(provider) => {
            let partial = is_partial(request.headers());
            let Some((session, renewed)) = current_session(request.headers(), provider.config(), !partial) else {
                let target = sign_in_address(request.method(), request.uri());
                // A live section's refresh would follow a redirect in the background, where nobody
                // sees the sign-in page; the script instead loads this address as the whole page.
                if partial {
                    let header = HeaderValue::from_str(&target).expect("sign-in target is valid ASCII");
                    return ([(REDIRECT_HEADER, header)], "").into_response();
                }
                return Redirect::to(&target).into_response();
            };
            (session, renewed)
        }
    };

    let (mut parts, mut body) = request.into_parts();
    if parts.method != Method::GET && parts.method != Method::HEAD {
        if let Err(response) = check_same_origin(&console, &parts.headers) {
            return response;
        }
        let fields = match Fields::read(body).await {
            Ok(fields) => fields,
            Err(rejection) => return rejection.into_response(),
        };
        if !verify_csrf(fields.get(CSRF_FIELD), &session.csrf_token) {
            return (
                StatusCode::FORBIDDEN,
                "the form is missing this session's CSRF token; reload the page and try again",
            )
                .into_response();
        }
        parts.extensions.insert(fields);
        body = Body::empty();
    }
    parts.extensions.insert(session);

    let mut response = next.run(Request::from_parts(parts, body)).await;
    if let Some(cookie) = renewed_cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

/// The session the request carries, within its limits, returning a renewed `Set-Cookie` header
/// when `renew` is true and `last_used_at` is a minute old.
pub(super) fn current_session(
    headers: &HeaderMap,
    config: &Config,
    renew: bool,
) -> Option<(Session, Option<HeaderValue>)> {
    let now = now();
    let mut cookie = open::<SessionCookie>(headers, config, SESSION).filter(|session| {
        now - session.issued_at < seconds(config.session_absolute)
            && now - session.last_used_at < seconds(config.session_idle)
    })?;
    let renewed = if renew && now - cookie.last_used_at >= RENEW_AFTER {
        cookie.last_used_at = now;
        Some(send_header(config, &cookie))
    } else {
        None
    };
    Some((Session { email: cookie.email, csrf_token: cookie.csrf_token, signed_in: true }, renewed))
}

/// Where to sign in and come back to this page; to the overview after a form, which cannot be
/// sent again by following a link.
fn sign_in_address(method: &Method, uri: &Uri) -> String {
    let here = match *method {
        Method::GET => uri.path_and_query().map_or("/", |path| path.as_str()),
        _ => "/",
    };
    let back: String = url::form_urlencoded::byte_serialize(here.as_bytes()).collect();
    format!("/auth/sign-in?return={back}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_origin_post_checks_sec_fetch_site_and_origin() {
        let mut headers = HeaderMap::new();
        assert!(same_origin_post(&headers, Some("https://console.example.com")), "clients without fetch metadata pass");

        headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("same-origin"));
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://console.example.com"));
        assert!(same_origin_post(&headers, Some("https://console.example.com")));

        headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("cross-site"));
        assert!(!same_origin_post(&headers, Some("https://console.example.com")));

        headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("same-site"));
        assert!(!same_origin_post(&headers, Some("https://console.example.com")));

        headers.remove(&SEC_FETCH_SITE);
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!same_origin_post(&headers, Some("https://console.example.com")));

        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin_post(&headers, Some("https://console.example.com")));
    }
}
