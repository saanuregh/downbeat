//! Signing in with OpenID Connect, and sessions, kept only in cookies.
//!
//! Sign-in is the authorization-code flow with PKCE (`S256`), `state` and `nonce` (RFC 9700). What
//! the callback must check waits in the `downbeat_sign_in` cookie for ten minutes. A session is the
//! `downbeat_session` cookie, which scripts cannot read, sent only over HTTPS and never on requests
//! from other sites. Both are encrypted and authenticated with the console's cookie key, so a
//! browser can neither read nor change them, and the console stores nothing: a session ends when
//! its times run out or the browser drops it.

use std::sync::Arc;

use anyhow::Context;
use axum::extract::{Query, Request, State as Extract};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cookie::{Cookie, CookieJar, Key, SameSite};
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreJwsSigningAlgorithm, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, Scope, TokenResponse,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::State;
use crate::access::granted_groups;
use crate::error::Failure;

const SESSION: &str = "downbeat_session";
const SIGN_IN: &str = "downbeat_sign_in";
/// The sign-in cookie is sent back by the identity provider's redirect, a request from another
/// site, which a `SameSite=Strict` cookie would miss; it is only sent to `/auth`.
const SIGN_IN_PATH: &str = "/auth";
/// How long a sign-in may take, in seconds.
const SIGN_IN_LIFETIME: i64 = 600;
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
struct SessionCookie {
    email: String,
    name: String,
    groups: Vec<String>,
    csrf_token: String,
    issued_at: i64,
    last_used_at: i64,
}

/// What the sign-in cookie holds until the callback.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignInCookie {
    state: String,
    pkce_verifier: String,
    nonce: String,
    return_to: String,
    created_at: i64,
}

/// The identity provider, discovered at start.
pub(crate) struct Provider {
    metadata: CoreProviderMetadata,
    /// The signature algorithms the provider says it signs identity tokens with, less any that
    /// are unsigned or use a shared secret.
    algorithms: Vec<CoreJwsSigningAlgorithm>,
    http: openidconnect::reqwest::Client,
    client_id: String,
    client_secret: String,
}

impl Provider {
    pub(crate) async fn discover(sign_in: &crate::config::SignIn) -> anyhow::Result<Provider> {
        let http = openidconnect::reqwest::ClientBuilder::new()
            // Following redirects would open the console up to request forgery.
            .redirect(openidconnect::reqwest::redirect::Policy::none())
            .build()?;
        let issuer = IssuerUrl::new(sign_in.issuer.clone())?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &http)
            .await
            .with_context(|| format!("discovering {}", sign_in.issuer))?;
        let client_secret = crate::config::secret_from_env(&sign_in.client_secret_env)?;
        let algorithms: Vec<CoreJwsSigningAlgorithm> = metadata
            .id_token_signing_alg_values_supported()
            .iter()
            .filter(|algorithm| {
                !matches!(
                    algorithm,
                    CoreJwsSigningAlgorithm::None
                        | CoreJwsSigningAlgorithm::HmacSha256
                        | CoreJwsSigningAlgorithm::HmacSha384
                        | CoreJwsSigningAlgorithm::HmacSha512
                )
            })
            .cloned()
            .collect();
        anyhow::ensure!(
            !algorithms.is_empty(),
            "{} signs identity tokens with no algorithm the console accepts",
            sign_in.issuer
        );
        Ok(Provider { metadata, algorithms, http, client_id: sign_in.client_id.clone(), client_secret })
    }
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The cookie `name` from the request, opened with the key; `None` when it is missing, changed,
/// sealed with another key or as another cookie, or not what this console writes.
fn opened<T: DeserializeOwned>(key: &Key, headers: &HeaderMap, name: &str) -> Option<T> {
    let mut jar = CookieJar::new();
    for value in headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()) {
        for cookie in Cookie::split_parse(value.to_owned()).flatten() {
            jar.add_original(cookie);
        }
    }
    let cookie = jar.private(key).get(name)?;
    serde_json::from_str(cookie.value()).ok()
}

/// The largest cookie browsers keep, counted over the whole `Set-Cookie` value to stay on the safe
/// side.
const MAX_COOKIE_BYTES: usize = 4096;

/// A `Set-Cookie` value: `value` as JSON, encrypted with the key under the cookie's name.
fn sealed(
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
fn removal(name: &'static str, path: &'static str, same_site: SameSite) -> HeaderValue {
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

fn session_cookie(state: &State, session: &SessionCookie) -> HeaderValue {
    let absolute = seconds(state.config.session_absolute);
    let max_age = absolute.saturating_sub(now().saturating_sub(session.issued_at));
    sealed(&state.cookie_key, SESSION, "/", SameSite::Strict, max_age, session)
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// A refused sign-in, in the log; `actor` is the email, when the identity token gave a valid one.
fn refused(actor: Option<&str>, reason: &str) {
    if let Some(actor) = actor {
        tracing::warn!(actor, action = "sign_in_refused", reason, "a sign-in was refused");
    } else {
        tracing::warn!(action = "sign_in_refused", reason, "a sign-in was refused");
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct LoginQuery {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

/// `GET /auth/login`: sends the browser to the identity provider.
pub(crate) async fn login(
    Extract(state): Extract<State>,
    Query(query): Query<LoginQuery>,
) -> Result<Response, Failure> {
    let return_to = safe_return(query.return_to.as_deref());
    let Some(provider) = &state.provider else { return Ok(Redirect::to(&return_to).into_response()) };
    let redirect = RedirectUrl::new(format!("{}/auth/callback", state.config.public_url))
        .map_err(|error| Failure::internal(error.to_string()))?;
    let client = CoreClient::from_provider_metadata(
        provider.metadata.clone(),
        ClientId::new(provider.client_id.clone()),
        Some(ClientSecret::new(provider.client_secret.clone())),
    )
    .set_redirect_uri(redirect);
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, csrf, nonce) = client
        .authorize_url(CoreAuthenticationFlow::AuthorizationCode, CsrfToken::new_random, Nonce::new_random)
        .add_scope(Scope::new("email".to_owned()))
        .add_scope(Scope::new("profile".to_owned()))
        .set_pkce_challenge(challenge)
        .url();
    let pending = SignInCookie {
        state: csrf.secret().clone(),
        pkce_verifier: verifier.secret().clone(),
        nonce: nonce.secret().clone(),
        return_to,
        created_at: now(),
    };
    let mut response = Redirect::to(url.as_str()).into_response();
    let cookie = sealed(&state.cookie_key, SIGN_IN, SIGN_IN_PATH, SameSite::Lax, SIGN_IN_LIFETIME, &pending);
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

/// Only paths on this console, so the return address cannot send the browser elsewhere.
fn safe_return(path: Option<&str>) -> String {
    match path {
        // Browsers drop tabs and newlines when reading a URL, so "/\t/x" would become "//x".
        Some(path)
            if path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains('\\')
                && !path.chars().any(char::is_control) =>
        {
            path.to_owned()
        }
        _ => "/".to_owned(),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CallbackQuery {
    code: String,
    state: String,
}

/// `GET /auth/callback`: checks the provider's answer and starts a session. The sign-in cookie is
/// cleared whatever the answer, so a callback cannot be used twice from the same browser.
pub(crate) async fn callback(
    Extract(state): Extract<State>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    let mut response = sign_in(&state, query, &headers).await.unwrap_or_else(IntoResponse::into_response);
    response.headers_mut().append(header::SET_COOKIE, removal(SIGN_IN, SIGN_IN_PATH, SameSite::Lax));
    response
}

async fn sign_in(state: &State, query: CallbackQuery, headers: &HeaderMap) -> Result<Response, Failure> {
    let provider = state.provider.as_ref().ok_or_else(|| Failure::not_found("sign-in is not configured"))?;
    let Some(pending) = opened::<SignInCookie>(&state.cookie_key, headers, SIGN_IN)
        .filter(|pending| pending.state == query.state && now() - pending.created_at <= SIGN_IN_LIFETIME)
    else {
        refused(None, "the sign-in cookie is missing, expired or for another sign-in");
        return Err(Failure::unauthorized("this sign-in has expired or was not started here; try again"));
    };
    let redirect = RedirectUrl::new(format!("{}/auth/callback", state.config.public_url))
        .map_err(|error| Failure::internal(error.to_string()))?;
    let client = CoreClient::from_provider_metadata(
        provider.metadata.clone(),
        ClientId::new(provider.client_id.clone()),
        Some(ClientSecret::new(provider.client_secret.clone())),
    )
    .set_redirect_uri(redirect);
    let tokens = client
        .exchange_code(AuthorizationCode::new(query.code))
        .map_err(|error| Failure::internal(error.to_string()))?
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier))
        .request_async(&provider.http)
        .await
        .map_err(|error| {
            refused(None, "the identity provider refused the code");
            Failure::unauthorized(format!("the identity provider refused the sign-in: {error}"))
        })?;
    let id_token = tokens.id_token().ok_or_else(|| {
        refused(None, "no identity token");
        Failure::unauthorized("the identity provider returned no identity token")
    })?;
    // Checks the signature, issuer, audience, expiry and nonce.
    let claims = id_token
        .claims(&client.id_token_verifier().set_allowed_algs(provider.algorithms.clone()), &Nonce::new(pending.nonce))
        .map_err(|error| {
            refused(None, "the identity token is not valid");
            Failure::unauthorized(format!("the identity token is not valid: {error}"))
        })?;
    let email = claims.email().map(|email| email.as_str().to_owned()).ok_or_else(|| {
        refused(None, "the identity token has no email address");
        Failure::unauthorized("the identity provider did not share an email address")
    })?;
    // An email the provider has not verified could be anyone's, and grants follow emails.
    if claims.email_verified() != Some(true) {
        refused(Some(&email), "the email address is not verified");
        return Err(Failure::forbidden("the identity provider has not verified this email address"));
    }
    let name =
        claims.name().and_then(|names| names.get(None)).map_or_else(|| email.clone(), |name| name.as_str().to_owned());
    let sign_in = state.config.sign_in.as_ref().expect("a provider implies sign-in settings");
    let groups = groups_of(&id_token.to_string(), &sign_in.groups_claim);

    let domain_ok = email
        .rsplit_once('@')
        .is_some_and(|(_, domain)| sign_in.allowed_domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(domain)));
    let group_ok = groups.iter().any(|group| sign_in.allowed_groups.contains(group));
    if !domain_ok && !group_ok {
        refused(Some(&email), "not in an allowed domain or group");
        return Err(Failure::forbidden("you may not sign in to this console; ask its administrators"));
    }
    let started = now();
    let session = SessionCookie {
        groups: granted_groups(&state.config, groups),
        email,
        name,
        csrf_token: random_token(),
        issued_at: started,
        last_used_at: started,
    };
    let cookie = session_cookie(state, &session);
    // A browser silently drops a larger cookie, which would send the person round sign-in forever.
    if cookie.len() > MAX_COOKIE_BYTES {
        refused(Some(&session.email), "the session does not fit in a cookie");
        return Err(Failure::forbidden(
            "your name and groups are too long to keep in this console's session; ask its administrators",
        ));
    }
    tracing::info!(actor = session.email, action = "sign_in", "signed in");
    let mut response = Redirect::to(&pending.return_to).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

/// The groups claim, read from the identity token's payload once its signature has been checked.
fn groups_of(id_token: &str, claim: &str) -> Vec<String> {
    let payload = id_token.split('.').nth(1).and_then(|part| URL_SAFE_NO_PAD.decode(part).ok());
    let claims: serde_json::Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    claims
        .get(claim)
        .and_then(serde_json::Value::as_array)
        .map_or_default(|groups| groups.iter().filter_map(|group| group.as_str().map(str::to_owned)).collect())
}

/// `POST /auth/logout`: tells the browser to drop the session, when the request carries its CSRF
/// token. A copy of the cookie kept elsewhere stays valid until it expires.
pub(crate) async fn logout(Extract(state): Extract<State>, headers: HeaderMap) -> Response {
    if let Some(session) = opened::<SessionCookie>(&state.cookie_key, &headers, SESSION) {
        let csrf = headers.get("x-csrf-token").and_then(|value| value.to_str().ok());
        if csrf != Some(session.csrf_token.as_str()) {
            return Failure::forbidden("signing out needs this session's CSRF token").into_response();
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
            return Failure::forbidden("the request is missing this session's CSRF token").into_response();
        }
    }
    request.extensions_mut().insert(Arc::new(session));
    let mut response = next.run(request).await;
    if let Some(cookie) = renewed {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn authenticate(state: &State, headers: &HeaderMap) -> Result<(Session, Option<HeaderValue>), Failure> {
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
        return Err(Failure::unauthorized("sign in first"));
    }
    let now = now();
    let mut session = opened::<SessionCookie>(&state.cookie_key, headers, SESSION)
        .filter(|session| {
            now - session.issued_at < seconds(state.config.session_absolute)
                && now - session.last_used_at < seconds(state.config.session_idle)
        })
        .ok_or_else(|| Failure::unauthorized("the session has ended; sign in again"))?;
    let renewed = (now - session.last_used_at >= RENEW_AFTER).then(|| {
        session.last_used_at = now;
        session_cookie(state, &session)
    });
    let person = Person { email: session.email, name: session.name, groups: session.groups };
    Ok((Session { person, csrf_token: session.csrf_token }, renewed))
}

/// In `--local` mode everyone is an administrator, so a page elsewhere must not reach the console
/// by pointing its own name at this machine (DNS rebinding): every route answers only to this
/// machine's own names.
pub(crate) async fn local_host_only(Extract(state): Extract<State>, request: Request, next: Next) -> Response {
    if state.config.local {
        let port = state.config.listen.port();
        let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
        let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")];
        if !ours.iter().any(|name| name == host) {
            return Failure::forbidden("in --local mode the console answers only to 127.0.0.1, localhost or [::1]")
                .into_response();
        }
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_return_address_stays_on_this_console() {
        assert_eq!(safe_return(Some("/runs?status=failed")), "/runs?status=failed");
        assert_eq!(safe_return(Some("https://evil.example")), "/");
        assert_eq!(safe_return(Some("//evil.example")), "/");
        assert_eq!(safe_return(Some("/\t/evil.example")), "/");
        assert_eq!(safe_return(Some("/\n/evil.example")), "/");
        assert_eq!(safe_return(None), "/");
    }
}
