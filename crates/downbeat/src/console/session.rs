//! Sessions, kept only in cookies. Signing in, which starts one, is in `sign_in.rs`.
//!
//! A session is the `__Host-downbeat_session` cookie, which scripts cannot read, sent only over
//! HTTPS, never on requests other sites make (other than following a link), and only to this host.
//! It and the sign-in cookie are Topcoat private cookies: encrypted and authenticated with the
//! console's cookie key, under their own names, so a browser can neither read nor change them, and
//! the console stores nothing. A session ends when its times run out or the browser drops it.
//!
//! When the public URL is plain `http` on this machine, the cookies go without `Secure`, and so
//! without the `__Host-` prefix, which needs it.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use topcoat::context::{Cx, context};
use topcoat::cookie::{Cookie, Cookies, Key, SameSite, private_cookies};
use topcoat::htmx::{HxRedirect, hx_request};
use topcoat::router::error::see_other;
use topcoat::router::response::{IntoResponse, Response};
use topcoat::router::{Body, Method, Next, StatusCode, body_limit, layer, request, to_bytes};

use super::config::Config;
use super::{Access, Console};
use crate::operations::Actor;

/// The session cookie's name, before any prefix.
pub(super) const SESSION: &str = "downbeat_session";
/// The sign-in-in-progress cookie's name, before any prefix.
pub(super) const SIGN_IN: &str = "downbeat_sign_in";
/// How old, in seconds, a session's `last_used_at` may get before a request sends the cookie again.
const RENEW_AFTER: i64 = 60;
/// The largest cookie browsers keep, counted over the whole `Set-Cookie` value to stay on the safe
/// side.
const MAX_COOKIE_BYTES: usize = 4096;
/// The form field every POST to a console page carries the session's CSRF token in.
pub(crate) const CSRF_FIELD: &str = "csrf";
/// The stand-in person of `--local` mode.
pub(crate) const LOCAL_EMAIL: &str = "local@localhost";

/// Who is signed in, for the page being answered.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub(crate) email: String,
    /// What every form this person posts must carry in its `csrf` field.
    pub(crate) csrf_token: String,
    /// False in `--local` mode, where there is nobody to sign out.
    pub(crate) signed_in: bool,
}

impl Session {
    /// The person as the operations' audit names them.
    pub(crate) fn actor(&self) -> Actor {
        Actor::Person { email: self.email.clone() }
    }
}

/// The signed-in person. Every page has one: [`signed_in`] wraps every page and sends anyone
/// without a session to sign in first.
pub(crate) fn current(cx: &Cx) -> &Session {
    context::<Session>(cx)
}

/// What the session cookie holds. Times are Unix seconds.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionCookie {
    pub(super) email: String,
    pub(super) name: String,
    /// The provider's groups at sign-in that the console's `allowed_groups` lists.
    pub(super) groups: Vec<String>,
    pub(super) csrf_token: String,
    pub(super) issued_at: i64,
    pub(super) last_used_at: i64,
}

/// A new random token, for CSRF.
pub(super) fn random_token() -> String {
    openidconnect::CsrfToken::new_random_len(32).secret().clone()
}

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// The cookie `base` as this console names it: with the `__Host-` prefix unless its cookies go
/// without `Secure`.
pub(super) fn cookie_name(config: &Config, base: &str) -> String {
    if config.loopback_http { base.to_owned() } else { format!("__Host-{base}") }
}

/// The console's cookie jar: encrypted with its key, and every cookie HttpOnly, SameSite=Lax, for
/// the whole host, and Secure unless the public URL is plain `http` on this machine. Lax, not
/// Strict: the identity provider's redirect back, and links from mail or chat, are navigations from
/// another site, which must still arrive signed in.
fn jar<'cx>(cx: &'cx Cx, config: &Config) -> impl Cookies + 'cx {
    let secure = !config.loopback_http;
    private_cookies(cx)
        .override_http_only(true)
        .override_same_site(SameSite::Lax)
        .override_path("/")
        .override_secure(secure)
}

/// The cookie `base`, opened; `None` when it is missing, changed, sealed with another key or as
/// another cookie, or not what this console writes.
pub(super) fn open<T: DeserializeOwned>(cx: &Cx, config: &Config, base: &str) -> Option<T> {
    let cookie = jar(cx, config).get(&cookie_name(config, base))?;
    serde_json::from_str(cookie.value()).ok()
}

/// Sends the cookie `base` holding `value`, for `max_age` seconds. Refuses one too large for
/// browsers to keep, which they would drop silently.
pub(super) fn seal(cx: &Cx, config: &Config, base: &str, value: &impl Serialize, max_age: i64) -> Result<(), TooLarge> {
    let json = serde_json::to_string(value).expect("a cookie's fields serialise");
    let cookie = Cookie::build((cookie_name(config, base), json))
        .path("/")
        .http_only(true)
        .secure(!config.loopback_http)
        .same_site(SameSite::Lax)
        .max_age(cookie::time::Duration::seconds(max_age))
        .build();
    let mut measure = cookie::CookieJar::new();
    measure.private_mut(context::<Key>(cx)).add(cookie.clone());
    let size = measure.get(cookie.name()).map_or(0, |sealed| sealed.to_string().len());
    if size > MAX_COOKIE_BYTES {
        return Err(TooLarge);
    }
    jar(cx, config).add(cookie);
    Ok(())
}

/// A cookie larger than browsers keep.
#[derive(Debug)]
pub(super) struct TooLarge;

/// Tells the browser to drop the cookie `base`.
pub(super) fn remove(cx: &Cx, config: &Config, base: &str) {
    jar(cx, config).remove(Cookie::build((cookie_name(config, base), "")).path("/").build());
}

/// Sends the session cookie, which lasts until its absolute limit.
pub(super) fn send(cx: &Cx, config: &Config, session: &SessionCookie) -> Result<(), TooLarge> {
    let max_age = seconds(config.session_absolute).saturating_sub(now().saturating_sub(session.issued_at));
    seal(cx, config, SESSION, session, max_age)
}

/// Wraps every console page: finds who is signed in, or sends the browser to sign in and come
/// back (through `HX-Redirect` for an htmx request); refuses a POST without the session's CSRF
/// token; and sends the session again when its `last_used_at` is a minute old, so the idle limit
/// counts from the last use.
#[layer("/(console)")]
pub(super) async fn signed_in(cx: &Cx, body: Body, next: Next<'_>) -> topcoat::Result<Response> {
    let session = match &context::<Console>(cx).access {
        Access::Local { csrf_token, .. } => {
            Session { email: LOCAL_EMAIL.to_owned(), csrf_token: csrf_token.clone(), signed_in: false }
        }
        Access::SignIn(provider) => {
            let Some(session) = current_session(cx, provider.config()) else {
                // A live section's refresh would follow a redirect in the background, and sign-in
                // would then replace the sign-in cookie of one in progress in another tab; htmx
                // instead loads this address as the whole page.
                if hx_request(cx) {
                    return (HxRedirect(sign_in_address(cx)), "").into_response(cx);
                }
                return see_other(sign_in_address(cx)).into_response(cx);
            };
            session
        }
    };
    let body = if request::method(cx) == Method::GET || request::method(cx) == Method::HEAD {
        body
    } else {
        let bytes = to_bytes(body, body_limit(cx)).await?;
        let sent = openidconnect::url::form_urlencoded::parse(&bytes)
            .find(|(name, _)| name == CSRF_FIELD)
            .map(|(_, value)| value.into_owned());
        if sent.as_deref() != Some(session.csrf_token.as_str()) {
            return (
                StatusCode::FORBIDDEN,
                "the form is missing this session's CSRF token; reload the page and try again",
            )
                .into_response(cx);
        }
        Body::from(bytes)
    };
    next.run(&cx.with(session), body).await
}

/// The session the request carries, within its limits, sending it again when it is a minute old.
fn current_session(cx: &Cx, config: &Config) -> Option<Session> {
    let now = now();
    let mut cookie = open::<SessionCookie>(cx, config, SESSION).filter(|session| {
        now - session.issued_at < seconds(config.session_absolute)
            && now - session.last_used_at < seconds(config.session_idle)
    })?;
    if now - cookie.last_used_at >= RENEW_AFTER {
        cookie.last_used_at = now;
        // It fitted when it was first sent, and only a time changed.
        let _ = send(cx, config, &cookie);
    }
    Some(Session { email: cookie.email, csrf_token: cookie.csrf_token, signed_in: true })
}

/// Where to sign in and come back to this page; to the overview after a form, which cannot be
/// sent again by following a link.
fn sign_in_address(cx: &Cx) -> String {
    let uri = request::uri(cx);
    let here = match request::method(cx) {
        &Method::GET => uri.path_and_query().map_or("/", |path| path.as_str()),
        _ => "/",
    };
    let back: String = openidconnect::url::form_urlencoded::byte_serialize(here.as_bytes()).collect();
    format!("/auth/sign-in?return={back}")
}
