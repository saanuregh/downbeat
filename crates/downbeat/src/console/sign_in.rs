//! Signing in with OpenID Connect, which starts a session (`session.rs`), and signing out.
//!
//! Sign-in is the authorization-code flow with PKCE (`S256`), `state` and `nonce` (RFC 9700). What
//! the callback must check waits for ten minutes in a cookie named `__Host-downbeat_sign_in_` and the
//! sign-in's `state`, encrypted like the session cookie. Every sign-in asks for the provider's account chooser
//! (`prompt=select_account`), because without it a provider signs in a browser's only account
//! without asking. Sign-in requires a verified email that satisfies any configured allowlists
//! (`DOWNBEAT_ALLOWED_*`) and resolves to at least view access under the active authority before a
//! session cookie is issued; the cookie stores only the groups required by the active authority.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use openidconnect::core::{CoreAuthPrompt, CoreAuthenticationFlow};
use openidconnect::{
    AuthorizationCode, ClaimsVerificationError, CsrfToken, Nonce, PkceCodeChallenge, PkceCodeVerifier, Scope,
    SignatureVerificationError, TokenResponse,
};
use serde::{Deserialize, Serialize};

use super::components::with_query;
use super::config::SignIn;
use super::forms::Fields;
use super::oidc::{ACCEPTED_ALGORITHMS, Provider, groups_of};
use super::session::{self, ActiveSession, CSRF_FIELD, SESSION, SIGN_IN, SessionCookie, now, random_token};
use super::{Console, SignInMode, components};
use crate::access::{Authority, Who};

/// How long a sign-in may take, in seconds.
const SIGN_IN_LIFETIME: i64 = 600;

/// The most sign-ins a browser keeps in progress; one more forgets the others, so that sign-ins
/// never finished do not pile up in the headers of its requests.
const MAX_SIGN_INS: usize = 5;

/// Cap on removal `Set-Cookie` headers emitted by `GET /auth/start` so crafted cookie floods
/// cannot amplify response headers.
const MAX_SIGN_IN_REMOVALS: usize = 20;

/// Maximum length of a sign-in cookie `state` suffix we will emit a removal header for.
const MAX_STATE_LEN: usize = 64;

/// The longest return path kept for after sign-in; a longer one returns to the overview, so the
/// sign-in cookie stays well within what browsers keep.
const MAX_RETURN_PATH: usize = 1024;

/// What the sign-in cookie holds until the callback. Unknown fields are ignored so rolling deploys
/// can add fields without breaking sign-ins in flight, and `had_session` is omitted when `false` so
/// normal unauthenticated sign-ins keep the original 5-field shape for older replicas.
#[derive(Debug, Serialize, Deserialize)]
struct SignInCookie {
    state: String,
    pkce_verifier: String,
    nonce: String,
    return_to: String,
    created_at: i64,
    /// Whether the browser already held an active session when `/auth/start` ran. Explicit
    /// re-authentication while already signed in always rotates the CSRF token; two unauthenticated
    /// windows finishing sign-in concurrently share the first window's CSRF token so open forms
    /// keep posting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    had_session: bool,
}

/// A refused sign-in: the answer's status and a sentence for the person.
#[derive(Debug)]
struct Refusal {
    status: StatusCode,
    message: String,
}

impl Refusal {
    /// Logs the refusal; `actor` is the email, when the identity token gave a valid one.
    fn logged(status: StatusCode, actor: Option<&str>, reason: &str, message: impl Into<String>) -> Refusal {
        if let Some(actor) = actor {
            tracing::warn!(actor, action = "sign_in_refused", reason, "a sign-in was refused");
        } else {
            tracing::warn!(action = "sign_in_refused", reason, "a sign-in was refused");
        }
        Refusal { status, message: message.into() }
    }

    fn internal(detail: &str) -> Refusal {
        tracing::error!(detail, "a sign-in failed");
        Refusal {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "sign-in failed due to an internal configuration error; ask its administrators".to_owned(),
        }
    }

    fn unavailable(actor: &str, detail: &str) -> Refusal {
        tracing::error!(actor, %detail, "access resolution failed");
        Refusal {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "could not verify your access; try again".to_owned(),
        }
    }
}

/// The provider, or `None` in `DOWNBEAT_LOCAL` mode, which signs nobody in.
fn provider(console: &Console) -> Option<&Provider> {
    match &console.sign_in {
        SignInMode::SignIn(provider) => Some(provider),
        SignInMode::Local { .. } => None,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct LoginQuery {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

/// Where the pages' buttons start a sign-in. A link and not a form, whose redirect to the provider the
/// content policy's `form-action` would stop.
const START: &str = "/auth/start";

/// `GET /auth/sign-in`: where a browser without a session lands. It goes on to the provider only when the
/// person clicks, and then back to `return`; straight there once another window has signed in.
pub(super) async fn sign_in_page(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    Query(query): Query<LoginQuery>,
) -> Response {
    let return_to = safe_return(query.return_to.as_deref());
    let Some(provider) = provider(&console) else {
        return Redirect::to(&return_to).into_response();
    };
    let clear_cookie = match session::current_session(&headers, provider.config(), &console.authority, false).await {
        ActiveSession::Valid(..) => return Redirect::to(&return_to).into_response(),
        ActiveSession::Rejected { clear } => clear,
        ActiveSession::Unavailable(detail) => {
            tracing::error!(%detail, "access resolution failed");
            false
        }
    };
    let message = format!("Use your {} account.", provider.issuer_host());
    let start = with_query(START, "return", Some(&return_to));
    let mut response = components::plain_page("Sign in", &message, (&start, "Sign in")).into_response();
    if clear_cookie {
        response.headers_mut().append(header::SET_COOKIE, session::remove_header(provider.config(), SESSION));
    }
    response
}

/// `GET /auth/start`: sends the browser to the identity provider, to come back to `return`.
pub(super) async fn login(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    query: Result<Query<LoginQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let return_to = safe_return(query.return_to.as_deref());
    let Some(provider) = provider(&console) else {
        return Redirect::to(&return_to).into_response();
    };
    let metadata = provider.cached_metadata().await;
    let client = match provider.client(metadata) {
        Ok(client) => client,
        Err(detail) => return refused(&Refusal::internal(&detail)),
    };
    let config = provider.config();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let mut auth = client
        .authorize_url(CoreAuthenticationFlow::AuthorizationCode, CsrfToken::new_random, Nonce::new_random)
        .add_scope(Scope::new("email".to_owned()))
        .add_scope(Scope::new("profile".to_owned()));
    for scope in &config.sign_in.oidc_scopes {
        auth = auth.add_scope(Scope::new(scope.clone()));
    }
    let (url, csrf, nonce) = auth.add_prompt(CoreAuthPrompt::SelectAccount).set_pkce_challenge(challenge).url();
    let had_session =
        matches!(session::current_session(&headers, config, &console.authority, false).await, ActiveSession::Valid(..));
    let pending = SignInCookie {
        state: csrf.secret().clone(),
        pkce_verifier: verifier.secret().clone(),
        nonce: nonce.secret().clone(),
        return_to,
        created_at: now(),
        had_session,
    };
    let name = sign_in_cookie(&pending.state);
    let cookie = session::seal_header(config, &name, &pending, SIGN_IN_LIFETIME);
    let mut response = Redirect::to(url.as_str()).into_response();
    response.headers_mut().append(header::SET_COOKIE, cookie);
    let others: Vec<String> = session::names_starting(&headers, config, SIGN_IN)
        .into_iter()
        .filter(|cookie_name| valid_sign_in_cookie(cookie_name))
        .collect();
    if others.len() >= MAX_SIGN_INS {
        for other in others.into_iter().take(MAX_SIGN_IN_REMOVALS) {
            response.headers_mut().append(header::SET_COOKIE, session::remove_header(config, &other));
        }
    }
    response
}

/// The name of the cookie of the sign-in with this `state`.
fn sign_in_cookie(state: &str) -> String {
    format!("{SIGN_IN}{state}")
}

/// Checks that a client-supplied sign-in cookie name carries a plausible URL-safe base64 `state`
/// suffix so `GET /auth/start` never reflects arbitrary cookie names back in `Set-Cookie`.
fn valid_sign_in_cookie(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(SIGN_IN) else {
        return false;
    };
    (1..=MAX_STATE_LEN).contains(&suffix.len())
        && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Only printable ASCII paths on this console outside `/auth`, so the return address cannot send
/// the browser elsewhere, inject invalid header bytes, or trigger `/auth/start` redirect loops.
fn safe_return(path: Option<&str>) -> String {
    match path {
        Some(path)
            if path.len() <= MAX_RETURN_PATH
                && path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains('\\')
                && path.bytes().all(|byte| byte.is_ascii_graphic())
                && !is_auth_path(path) =>
        {
            path.to_owned()
        }
        _ => "/".to_owned(),
    }
}

fn is_auth_path(path: &str) -> bool {
    path == "/auth" || path.starts_with("/auth/") || path.starts_with("/auth?") || path.starts_with("/auth#")
}

/// The provider's answer: a code, or an error (RFC 6749 §4.1.2.1), with the sign-in's `state`.
#[derive(Debug, Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /auth/callback`: checks the provider's answer and starts a session. The sign-in's cookie is
/// cleared whatever the answer, and its `state` is marked consumed in memory so replaying a kept
/// copy of the cookie cannot amplify requests to the identity provider.
pub(super) async fn callback(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Response {
    let Some(provider) = provider(&console) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let config = provider.config();
    let (signed_in, used) = match query {
        Ok(Query(query)) => {
            let name = query.state.as_deref().map(sign_in_cookie);
            let pending = name.as_deref().and_then(|name| session::open(&headers, config, name));
            let used = name.filter(|_| pending.is_some());
            (sign_in(&headers, provider, &console.authority, &query, pending).await, used)
        }
        Err(error) => {
            let refusal = Refusal::logged(
                StatusCode::BAD_REQUEST,
                None,
                &format!("the callback's query could not be read: {error}"),
                "the identity provider's answer could not be read; try again",
            );
            (Err(refusal), None)
        }
    };
    let mut response = match signed_in {
        Ok((return_to, session_cookie)) => {
            let mut response = Redirect::to(&return_to).into_response();
            response.headers_mut().append(header::SET_COOKIE, session_cookie);
            response
        }
        Err(refusal) => refused(&refusal),
    };
    if let Some(used) = used
        && valid_sign_in_cookie(&used)
    {
        response.headers_mut().append(header::SET_COOKIE, session::remove_header(config, &used));
    }
    response
}

async fn sign_in(
    headers: &HeaderMap,
    provider: &Provider,
    authority: &Authority,
    query: &CallbackQuery,
    pending: Option<SignInCookie>,
) -> Result<(String, HeaderValue), Refusal> {
    let config = provider.config();
    let Some(pending) = pending.filter(|pending| {
        query.state.as_deref() == Some(pending.state.as_str()) && now() - pending.created_at <= SIGN_IN_LIFETIME
    }) else {
        return Err(Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the sign-in cookie is missing, expired or for another sign-in",
            "this sign-in has expired or was not started here; try again",
        ));
    };
    if !provider.consume_state(&pending.state, pending.created_at, SIGN_IN_LIFETIME) {
        return Err(Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the sign-in callback was already used",
            "this sign-in has expired or was not started here; try again",
        ));
    }
    let code = code_of(query)?;
    let (metadata, fetched_at) = provider.current_metadata().await.map_err(|error| {
        Refusal::logged(
            StatusCode::BAD_GATEWAY,
            None,
            &format!("discovering the identity provider failed: {error}"),
            "the identity provider could not be reached; try again",
        )
    })?;
    let client = provider.client(metadata).map_err(|detail| Refusal::internal(&detail))?;
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|error| Refusal::internal(&format!("the identity provider names no token endpoint: {error}")))?
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier))
        .request_async(provider.http())
        .await
        .map_err(|error| {
            Refusal::logged(
                StatusCode::UNAUTHORIZED,
                None,
                &format!("the identity provider refused the code: {error}"),
                "the identity provider refused the sign-in; try again",
            )
        })?;
    let id_token = tokens.id_token().ok_or_else(|| {
        Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "no identity token",
            "the identity provider returned no identity token",
        )
    })?;
    let nonce = Nonce::new(pending.nonce);
    let claims = verify_id_token(provider, &client, id_token, &nonce, fetched_at).await?;
    let email = claims.email().map(|email| email.as_str().to_owned()).ok_or_else(|| {
        Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the identity token has no email address",
            "the identity provider did not share an email address",
        )
    })?;
    // An email the provider has not verified could be anyone's, and the audit names people by it.
    if claims.email_verified() != Some(true) {
        return Err(Refusal::logged(
            StatusCode::FORBIDDEN,
            Some(&email),
            "the email address is not verified",
            "the identity provider has not verified this email address",
        ));
    }
    let raw_groups = groups_of(&id_token.to_string(), &config.sign_in.groups_claim);
    let subject = claims.subject().as_str().to_owned();
    let (cookie_subject, cookie_groups) =
        admit_and_resolve(&config.sign_in, authority, &email, &subject, raw_groups).await?;
    let started = now();
    // Preserve the token only when a second unauthenticated window signed in while this sign-in was
    // already in flight; explicit re-authentication always rotates the CSRF token.
    let csrf_token = if pending.had_session {
        random_token()
    } else {
        match session::current_session(headers, config, authority, false).await {
            ActiveSession::Valid(session, _) if session.email == email => session.csrf_token,
            _ => random_token(),
        }
    };
    let cookie = SessionCookie {
        email,
        csrf_token,
        issued_at: started,
        last_used_at: started,
        subject: cookie_subject,
        groups: cookie_groups,
    };
    let header = session::send_header(config, &cookie)
        .map_err(|msg| Refusal::logged(StatusCode::INTERNAL_SERVER_ERROR, Some(&cookie.email), &msg, msg.clone()))?;
    tracing::info!(actor = cookie.email, action = "sign_in", "signed in");
    Ok((pending.return_to, header))
}

/// Checks outer allowlists (`DOWNBEAT_ALLOWED_*`), filters groups to store in the session cookie,
/// and verifies that `authority` grants at least view access before a cookie is issued.
async fn admit_and_resolve(
    sign_in: &SignIn,
    authority: &Authority,
    email: &str,
    subject: &str,
    raw_groups: Vec<String>,
) -> Result<(Option<String>, Vec<String>), Refusal> {
    let has_outer_allowlist =
        !sign_in.allowed_domains.is_empty() || !sign_in.allowed_emails.is_empty() || !sign_in.allowed_groups.is_empty();
    if has_outer_allowlist {
        let matched = allowed_groups(sign_in, raw_groups.clone());
        if !may_sign_in(sign_in, email, &matched) {
            let reason = if sign_in.allowed_emails.is_empty() {
                "not in an allowed domain or group"
            } else {
                "not in an allowed email, domain or group"
            };
            return Err(Refusal::logged(
                StatusCode::FORBIDDEN,
                Some(email),
                reason,
                "you may not sign in to this console; ask its administrators",
            ));
        }
    }
    let cookie_groups = cookie_groups_for(sign_in, authority, raw_groups)
        .await
        .map_err(|err| Refusal::unavailable(email, &err.to_string()))?;
    let cookie_subject = match authority {
        Authority::Unrestricted | Authority::Local(_) => None,
        Authority::Env(_) | Authority::Database(_) | Authority::Custom { .. } => Some(subject.to_owned()),
    };
    let who = Who::person(email, subject).with_groups(cookie_groups.clone());
    match authority.resolve(&who).await {
        Ok(access) if access.can_view() => Ok((cookie_subject, cookie_groups)),
        Ok(_) => Err(Refusal::logged(
            StatusCode::FORBIDDEN,
            Some(email),
            "not assigned a console role",
            "you may not sign in to this console; ask its administrators",
        )),
        Err(detail) => Err(Refusal::unavailable(email, &detail)),
    }
}

/// Checks the identity token's signature, issuer, audience, expiry and nonce. On a signature
/// failure, refreshes cached discovery metadata/JWKS once in case the provider rotated keys.
async fn verify_id_token(
    provider: &Provider,
    client: &super::oidc::Client,
    id_token: &openidconnect::core::CoreIdToken,
    nonce: &Nonce,
    fetched_at: std::time::Instant,
) -> Result<openidconnect::core::CoreIdTokenClaims, Refusal> {
    let invalid = |error: ClaimsVerificationError| {
        Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            &format!("the identity token is not valid: {error}"),
            "the identity token is not valid; try again",
        )
    };
    let verifier = client.id_token_verifier().set_allowed_algs(ACCEPTED_ALGORITHMS);
    match id_token.claims(&verifier, nonce) {
        Ok(claims) => Ok(claims.clone()),
        Err(ClaimsVerificationError::SignatureVerification(
            SignatureVerificationError::NoMatchingKey | SignatureVerificationError::CryptoError(_),
        )) => {
            let (fresh, _) = provider.refresh_metadata_if_unchanged(fetched_at).await.map_err(|error| {
                Refusal::logged(
                    StatusCode::BAD_GATEWAY,
                    None,
                    &format!("refreshing the identity provider's keys failed: {error}"),
                    "the identity provider could not be reached; try again",
                )
            })?;
            let fresh_client = provider.client(fresh).map_err(|detail| Refusal::internal(&detail))?;
            let fresh_verifier = fresh_client.id_token_verifier().set_allowed_algs(ACCEPTED_ALGORITHMS);
            id_token.claims(&fresh_verifier, nonce).map_err(invalid).cloned()
        }
        Err(error) => Err(invalid(error)),
    }
}

/// The code the provider answered with, or its refusal.
fn code_of(query: &CallbackQuery) -> Result<String, Refusal> {
    match (&query.code, &query.error) {
        (_, Some(error)) => {
            let answer = match &query.error_description {
                Some(description) => format!("{error}: {description}"),
                None => error.clone(),
            };
            Err(Refusal::logged(
                StatusCode::UNAUTHORIZED,
                None,
                &format!("the identity provider answered {answer}"),
                format!("the identity provider refused the sign-in: {answer}"),
            ))
        }
        (Some(code), None) => Ok(code.clone()),
        (None, None) => Err(Refusal::logged(
            StatusCode::BAD_REQUEST,
            None,
            "the identity provider answered with neither a code nor an error",
            "the identity provider's answer could not be read; try again",
        )),
    }
}

/// Whether `email` satisfies the configured email/domain allowlist. When neither `allowed_domains`
/// nor `allowed_emails` is configured, any address passes; otherwise the email must match either
/// list (ASCII case-insensitive).
pub(super) fn address_allowed(sign_in: &SignIn, email: &str) -> bool {
    if sign_in.allowed_domains.is_empty() && sign_in.allowed_emails.is_empty() {
        return true;
    }
    let domain_ok = email
        .rsplit_once('@')
        .is_some_and(|(_, domain)| sign_in.allowed_domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(domain)));
    let email_ok = sign_in.allowed_emails.iter().any(|allowed| allowed.eq_ignore_ascii_case(email));
    domain_ok || email_ok
}

/// Whether the provider vouches for someone the console admits. Address rules (`allowed_domains`
/// OR `allowed_emails`) are intersected with `allowed_groups` when groups are configured.
fn may_sign_in(sign_in: &SignIn, email: &str, allowed_groups: &[String]) -> bool {
    if sign_in.allowed_domains.is_empty() && sign_in.allowed_emails.is_empty() && sign_in.allowed_groups.is_empty() {
        return false;
    }
    let group_ok = sign_in.allowed_groups.is_empty() || !allowed_groups.is_empty();
    address_allowed(sign_in, email) && group_ok
}

/// The person's groups that the console's `allowed_groups` lists.
fn allowed_groups(sign_in: &SignIn, groups: Vec<String>) -> Vec<String> {
    groups.into_iter().filter(|group| sign_in.allowed_groups.contains(group)).collect()
}

/// The groups to store in the session cookie: empty when unconfigured (preserving the 4-field 0.9
/// cookie), the sorted, deduplicated intersection with `allowed_groups` plus referenced role
/// groups under Tier 1 or database roles, or under Tier 2 all groups when `DOWNBEAT_GROUPS_CLAIM`
/// was explicitly set, filtered to `allowed_groups` when set, and otherwise empty.
async fn cookie_groups_for(
    sign_in: &SignIn,
    authority: &Authority,
    raw_groups: Vec<String>,
) -> sqlx::Result<Vec<String>> {
    let groups = match authority {
        Authority::Unrestricted | Authority::Local(_) => Vec::new(),
        Authority::Env(roles) => {
            let mut keep = roles.referenced_groups();
            keep.extend(sign_in.allowed_groups.iter().cloned());
            raw_groups.into_iter().filter(|group| keep.contains(group)).collect::<BTreeSet<_>>().into_iter().collect()
        }
        Authority::Database(pool) => {
            let mut keep = crate::store::access_grants::matching_groups(pool, &raw_groups).await?;
            keep.extend(sign_in.allowed_groups.iter().cloned());
            raw_groups.into_iter().filter(|group| keep.contains(group)).collect::<BTreeSet<_>>().into_iter().collect()
        }
        Authority::Custom { .. } => {
            if sign_in.groups_claim_explicit {
                raw_groups.into_iter().collect::<BTreeSet<_>>().into_iter().collect()
            } else if !sign_in.allowed_groups.is_empty() {
                raw_groups
                    .into_iter()
                    .filter(|group| sign_in.allowed_groups.contains(group))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            }
        }
    };
    Ok(groups)
}

/// The page that says why a sign-in was refused, with its status.
fn refused(refusal: &Refusal) -> Response {
    let page = components::plain_page("Sign-in refused", &refusal.message, (START, "Try again"));
    (refusal.status, page).into_response()
}

/// `POST /auth/sign-out`: tells the browser to drop the session, when the form carries its CSRF
/// token. Checks the session cookie before reading the request body so unauthenticated callers
/// cannot force a 2 MiB form parse.
pub(super) async fn logout(State(console): State<Arc<Console>>, headers: HeaderMap, body: Body) -> Response {
    let Some(provider) = provider(&console) else {
        return Redirect::to("/").into_response();
    };
    if let Err(response) = session::check_same_origin(&console, &headers) {
        return response;
    }
    let config = provider.config();
    if let Some(session) = session::open::<SessionCookie>(&headers, config, SESSION) {
        let fields = match Fields::read(body).await {
            Ok(fields) => fields,
            Err(rejection) => return rejection.into_response(),
        };
        if !session::verify_csrf(fields.get(CSRF_FIELD), &session.csrf_token) {
            return (
                StatusCode::FORBIDDEN,
                "signing out needs this session's CSRF token; reload the page and try again",
            )
                .into_response();
        }
        tracing::info!(actor = session.email, action = "sign_out", "signed out");
    }
    let remove = session::remove_header(config, SESSION);
    let mut response = Redirect::to("/auth/signed-out").into_response();
    response.headers_mut().append(header::SET_COOKIE, remove);
    response
}

/// `GET /auth/signed-out`: where signing out ends.
pub(super) async fn signed_out() -> Response {
    components::plain_page("Signed out", "You have signed out of the console.", (START, "Sign in")).into_response()
}

#[cfg(test)]
mod tests;
