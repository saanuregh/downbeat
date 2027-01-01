//! Sessions, kept only in cookies. Signing in, which starts one, is in `sign_in.rs`.
//!
//! A session is the `__Host-downbeat_session` cookie, which scripts cannot read, sent only over
//! HTTPS, never on requests other sites make (other than following a link), and only to this host.
//! It and the sign-in cookie are private cookies (encrypted and authenticated with the console's
//! cookie key via the `cookie` crate), under their own names, so a browser can neither read nor
//! change them, and the console stores nothing. Encoded session `Set-Cookie` headers are capped at
//! 3,800 bytes. Every request re-checks the session's timestamps, configured email/domain
//! allowlists, and—when an access authority is active—configured group allowlists and the authority
//! itself: a revoked session clears its cookie and redirects to sign-in, while a transient hook
//! failure answers `503` without clearing the cookie.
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
use super::{Console, SignInMode};
use crate::access::{Access, Authority, Who};
use crate::operations::{Actor, Permit};

/// The session cookie's name, before any prefix.
pub(super) const SESSION: &str = "downbeat_session";
/// What starts the name of a sign-in-in-progress cookie, before any prefix; the sign-in's `state`
/// ends it, so sign-ins in two windows of one browser each have their own.
pub(super) const SIGN_IN: &str = "downbeat_sign_in_";
/// How old, in seconds, a session's `last_used_at` may get before a request sends the cookie again.
const RENEW_AFTER: i64 = 60;
/// Maximum encoded byte length of the `Set-Cookie` header for a session cookie.
const MAX_SESSION_COOKIE_BYTES: usize = 3_800;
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
    permit: Permit,
}

impl Session {
    fn new(email: String, csrf_token: String, signed_in: bool, access: Access) -> Session {
        let permit = Permit::new(Actor::Person { email: email.clone() }, access);
        Session { email, csrf_token, signed_in, permit }
    }

    /// The resolved permissions for this session's person.
    pub(crate) fn access(&self) -> &Access {
        self.permit.access()
    }

    /// The permit for this signed-in person's request.
    pub(crate) fn permit(&self) -> &Permit {
        &self.permit
    }
}

/// What the session cookie holds. Times are Unix seconds. Unknown fields are ignored, and
/// `subject`/`groups` are omitted when empty so unconfigured consoles emit the 4-field 0.9 shape.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SessionCookie {
    pub(super) email: String,
    pub(super) csrf_token: String,
    pub(super) issued_at: i64,
    pub(super) last_used_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) subject: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) groups: Vec<String>,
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

/// A `Set-Cookie` header for `session`, lasting until its absolute limit, refusing any cookie
/// whose encoded header exceeds [`MAX_SESSION_COOKIE_BYTES`].
pub(super) fn send_header(config: &Config, session: &SessionCookie) -> Result<HeaderValue, String> {
    let max_age = seconds(config.session_absolute).saturating_sub(now().saturating_sub(session.issued_at));
    let header = seal_header(config, SESSION, session, max_age);
    if header.as_bytes().len() > MAX_SESSION_COOKIE_BYTES {
        return Err(
            "the session cookie exceeds the 3,800-byte limit; reduce the groups returned by the identity provider \
             or narrow DOWNBEAT_GROUPS_CLAIM"
                .to_owned(),
        );
    }
    Ok(header)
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
    match &console.sign_in {
        SignInMode::SignIn(provider) => Some(provider.config().public_origin()),
        SignInMode::Local { .. } => headers.get(header::HOST).and_then(|value| value.to_str().ok()).map(|host| {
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

/// The outcome of checking a request's session cookie against limits, allowlists, and authority.
pub(super) enum ActiveSession {
    /// A valid session and an optional renewed `Set-Cookie` header.
    Valid(Session, Option<HeaderValue>),
    /// No active session; `clear` is true when a stale or revoked cookie should be removed.
    Rejected { clear: bool },
    /// Access resolution failed temporarily; callers must answer `503` without clearing the cookie.
    Unavailable(String),
}

/// Wraps every console page: finds who is signed in, or sends the browser to sign in and come
/// back (through `X-Downbeat-Redirect` for a live refresh); refuses a POST without same-origin
/// headers (when sent) or the session's CSRF token (parsing [`Fields`] once and attaching it to
/// extensions); and sends the session again on full requests when its `last_used_at` is a minute
/// old, so the idle limit counts from the last human use rather than background live refreshes.
pub(super) async fn signed_in(State(console): State<Arc<Console>>, request: Request, next: Next) -> Response {
    let (session, renewed_cookie) = match &console.sign_in {
        SignInMode::Local { csrf_token } => {
            (Session::new(LOCAL_EMAIL.to_owned(), csrf_token.clone(), false, console.authority.local_access()), None)
        }
        SignInMode::SignIn(provider) => {
            let partial = is_partial(request.headers());
            match current_session(request.headers(), provider.config(), &console.authority, !partial).await {
                ActiveSession::Valid(session, renewed) => (session, renewed),
                ActiveSession::Rejected { clear } => {
                    let target = sign_in_address(request.method(), request.uri());
                    // A live section's refresh would follow a redirect in the background, where nobody
                    // sees the sign-in page; the script instead loads this address as the whole page.
                    let mut response = if partial {
                        let header = HeaderValue::from_str(&target).expect("sign-in target is valid ASCII");
                        ([(REDIRECT_HEADER, header)], "").into_response()
                    } else {
                        Redirect::to(&target).into_response()
                    };
                    if clear {
                        response.headers_mut().append(header::SET_COOKIE, remove_header(provider.config(), SESSION));
                    }
                    return response;
                }
                ActiveSession::Unavailable(detail) => {
                    tracing::error!(%detail, "access resolution failed");
                    return (StatusCode::SERVICE_UNAVAILABLE, "could not verify access permissions; try again")
                        .into_response();
                }
            }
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

/// The session the request carries, checked against time limits, allowlists, and `authority`,
/// returning a renewed `Set-Cookie` header when `renew` is true and `last_used_at` is a minute old.
pub(super) async fn current_session(
    headers: &HeaderMap,
    config: &Config,
    authority: &Authority,
    renew: bool,
) -> ActiveSession {
    let Some(mut cookie) = open::<SessionCookie>(headers, config, SESSION) else {
        return ActiveSession::Rejected { clear: false };
    };
    let now = now();
    if now - cookie.issued_at >= seconds(config.session_absolute)
        || now - cookie.last_used_at >= seconds(config.session_idle)
        || !super::sign_in::address_allowed(&config.sign_in, &cookie.email)
    {
        return ActiveSession::Rejected { clear: true };
    }
    if authority.is_custom() && cookie.subject.is_none() {
        return ActiveSession::Rejected { clear: true };
    }
    if !matches!(authority, Authority::Unrestricted)
        && !config.sign_in.allowed_groups.is_empty()
        && !cookie.groups.iter().any(|group| config.sign_in.allowed_groups.contains(group))
    {
        return ActiveSession::Rejected { clear: true };
    }
    let who =
        Who::person(&cookie.email, cookie.subject.as_deref().unwrap_or_default()).with_groups(cookie.groups.clone());
    let access = match authority.resolve(&who).await {
        Ok(access) if access.can_view() => access,
        Ok(_) => return ActiveSession::Rejected { clear: true },
        Err(detail) => return ActiveSession::Unavailable(detail),
    };
    let renewed = if renew && now - cookie.last_used_at >= RENEW_AFTER {
        cookie.last_used_at = now;
        match send_header(config, &cookie) {
            Ok(header) => Some(header),
            Err(msg) => {
                tracing::warn!(%msg, "skipping session cookie renewal");
                None
            }
        }
    } else {
        None
    };
    ActiveSession::Valid(Session::new(cookie.email, cookie.csrf_token, true, access), renewed)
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

    fn test_config(domains: &[&str], emails: &[&str], groups: &[&str]) -> Config {
        use std::sync::OnceLock;
        use std::time::Duration;

        use openidconnect::ClientSecret;

        use crate::console::config::SignIn;

        static TEST_KEY: OnceLock<cookie::Key> = OnceLock::new();
        let cookie_key = TEST_KEY.get_or_init(cookie::Key::generate).clone();

        Config {
            public_url: "http://127.0.0.1:7401".to_owned(),
            sign_in: SignIn {
                issuer: "http://127.0.0.1:8080".to_owned(),
                issuer_loopback_http: true,
                client_id: "console".to_owned(),
                oidc_scopes: Vec::new(),
                allowed_domains: domains.iter().map(|s| (*s).to_owned()).collect(),
                allowed_emails: emails.iter().map(|s| (*s).to_owned()).collect(),
                allowed_groups: groups.iter().map(|s| (*s).to_owned()).collect(),
                groups_claim: "groups".to_owned(),
                groups_claim_explicit: false,
            },
            client_secret: ClientSecret::new("secret".to_owned()),
            cookie_key,
            session_idle: Duration::from_hours(1),
            session_absolute: Duration::from_hours(3),
            loopback_http: true,
        }
    }

    fn cookie_headers(set_cookie: &HeaderValue) -> HeaderMap {
        let pair = set_cookie.to_str().unwrap().split(';').next().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(pair).unwrap());
        headers
    }

    #[test]
    fn send_header_enforces_the_3800_byte_cap_and_omits_empty_optional_fields() {
        let config = test_config(&["example.com"], &[], &[]);
        let started = now();
        let small = SessionCookie {
            email: "asha@example.com".to_owned(),
            csrf_token: "token".to_owned(),
            issued_at: started,
            last_used_at: started,
            subject: None,
            groups: Vec::new(),
        };
        let json = serde_json::to_value(&small).unwrap();
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["csrf_token", "email", "issued_at", "last_used_at"]);
        assert!(send_header(&config, &small).is_ok());

        let huge = SessionCookie {
            subject: Some("sub-1".to_owned()),
            groups: (0..80).map(|i| format!("very-long-identity-provider-group-name-{i:03}-padding")).collect(),
            ..small
        };
        let err = send_header(&config, &huge).unwrap_err();
        assert!(err.contains("3,800-byte limit"), "{err}");
        assert!(err.contains("DOWNBEAT_GROUPS_CLAIM"), "{err}");
    }

    #[tokio::test]
    async fn current_session_rejects_revoked_email_or_domain() {
        let before = test_config(&[], &["asha@example.com", "ben@example.com"], &[]);
        let started = now();
        let ben_cookie = send_header(
            &before,
            &SessionCookie {
                email: "ben@example.com".to_owned(),
                csrf_token: "token".to_owned(),
                issued_at: started,
                last_used_at: started,
                subject: None,
                groups: Vec::new(),
            },
        )
        .unwrap();
        let headers = cookie_headers(&ben_cookie);

        assert!(
            matches!(
                current_session(&headers, &before, &Authority::Unrestricted, false).await,
                ActiveSession::Valid(..)
            ),
            "allowed before narrowing"
        );

        let narrowed_emails = test_config(&[], &["asha@example.com"], &[]);
        assert!(
            matches!(
                current_session(&headers, &narrowed_emails, &Authority::Unrestricted, false).await,
                ActiveSession::Rejected { clear: true }
            ),
            "revoked when removed from emails"
        );

        let narrowed_domains = test_config(&["other.org"], &[], &[]);
        assert!(
            matches!(
                current_session(&headers, &narrowed_domains, &Authority::Unrestricted, false).await,
                ActiveSession::Rejected { clear: true }
            ),
            "revoked when domain removed"
        );
    }

    #[tokio::test]
    async fn legacy_four_field_cookie_upgrades_cleanly_under_tier_1_group_rules() {
        use crate::access::roles::EnvRoles;

        let config = test_config(&[], &[], &[]);
        let started = now();
        let legacy_json = serde_json::json!({
            "email": "asha@example.com",
            "csrf_token": "token",
            "issued_at": started,
            "last_used_at": started,
        });
        let legacy_header = seal_header(&config, SESSION, &legacy_json, 3600);
        let headers = cookie_headers(&legacy_header);

        // Under Tier 1 with a group: role, the 0.9 cookie lacks `groups` -> Rejected { clear: true }.
        let group_roles = EnvRoles::parse(Some("group:viewers"), None).unwrap().unwrap();
        assert!(matches!(
            current_session(&headers, &config, &Authority::Env(group_roles), false).await,
            ActiveSession::Rejected { clear: true }
        ));

        // Under Tier 1 with ALLOWED_GROUPS + email role, missing `groups` also clears cleanly.
        let config_with_allowed_groups = test_config(&[], &[], &["ops"]);
        let email_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
        assert!(matches!(
            current_session(&headers, &config_with_allowed_groups, &Authority::Env(email_roles), false).await,
            ActiveSession::Rejected { clear: true }
        ));
    }

    #[tokio::test]
    async fn custom_authority_clears_session_cookie_missing_subject() {
        let config = test_config(&[], &[], &[]);
        let started = now();
        let no_subject = send_header(
            &config,
            &SessionCookie {
                email: "asha@example.com".to_owned(),
                csrf_token: "token".to_owned(),
                issued_at: started,
                last_used_at: started,
                subject: None,
                groups: Vec::new(),
            },
        )
        .unwrap();
        let custom = Authority::custom(
            Arc::new(|_| Box::pin(async { Ok(Access::operator()) })),
            std::collections::BTreeSet::new(),
            std::collections::BTreeSet::new(),
        );
        assert!(matches!(
            current_session(&cookie_headers(&no_subject), &config, &custom, false).await,
            ActiveSession::Rejected { clear: true }
        ));

        let with_subject = send_header(
            &config,
            &SessionCookie {
                email: "asha@example.com".to_owned(),
                csrf_token: "token".to_owned(),
                issued_at: started,
                last_used_at: started,
                subject: Some("sub-1".to_owned()),
                groups: Vec::new(),
            },
        )
        .unwrap();
        assert!(matches!(
            current_session(&cookie_headers(&with_subject), &config, &custom, false).await,
            ActiveSession::Valid(..)
        ));
    }
}
