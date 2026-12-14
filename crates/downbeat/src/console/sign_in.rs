//! Signing in with OpenID Connect, which starts a session (`session.rs`), and signing out.
//!
//! Sign-in is the authorization-code flow with PKCE (`S256`), `state` and `nonce` (RFC 9700). What
//! the callback must check waits in the `__Host-downbeat_sign_in` cookie for ten minutes, encrypted
//! like the session cookie. Whoever the provider vouches for, with a verified email in an allowed
//! domain or a membership of an allowed group, may do everything in the console.

use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreJwsSigningAlgorithm, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, IssuerUrl, Nonce,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use serde::{Deserialize, Serialize};

use super::config::{Config, SignIn};
use super::forms::Fields;
use super::provider_http::ProviderHttp;
use super::session::{self, CSRF_FIELD, SESSION, SIGN_IN, SessionCookie, now, random_token};
use super::{Access, Console, Error, components};

/// How long a sign-in may take, in seconds.
const SIGN_IN_LIFETIME: i64 = 600;

/// The one algorithm an identity token may be signed with, whatever else the provider lists: OpenID
/// Connect's default, which every provider supports, because a shared-secret token could be forged
/// with the client secret and other algorithms add risk for no gain.
const ACCEPTED_ALGORITHM: CoreJwsSigningAlgorithm = CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256;

/// The longest return path kept for after sign-in; a longer one returns to the overview, so the
/// sign-in cookie stays well within what browsers keep.
const MAX_RETURN_PATH: usize = 1024;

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

/// How long cached OIDC discovery metadata (including its JWKS) is reused before refreshing.
const METADATA_TTL: std::time::Duration = std::time::Duration::from_secs(3600);
/// Minimum interval between on-demand JWKS refreshes after a token verification failure.
const REFRESH_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

struct Discovered {
    metadata: CoreProviderMetadata,
    fetched_at: std::time::Instant,
    refreshed_on_failure_at: Option<std::time::Instant>,
}

/// The identity provider, discovered at start and refreshed periodically or on key rotation, and
/// the console's settings.
pub(crate) struct Provider {
    discovered: tokio::sync::RwLock<Discovered>,
    http: ProviderHttp,
    config: Config,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider").field("issuer", &self.config.sign_in.issuer).finish_non_exhaustive()
    }
}

type Client =
    CoreClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointMaybeSet, EndpointMaybeSet>;

impl Provider {
    pub(super) async fn discover(config: Config) -> Result<Provider, Error> {
        let sign_in = &config.sign_in;
        let discovery = |source: Box<dyn std::error::Error + Send + Sync>| Error::Discovery {
            issuer: sign_in.issuer.clone(),
            source,
        };
        let http = ProviderHttp::new(!sign_in.issuer_loopback_http).map_err(|error| discovery(error.into()))?;
        let metadata = fetch_metadata(&sign_in.issuer, &http).await.map_err(discovery)?;
        Ok(Provider {
            discovered: tokio::sync::RwLock::new(Discovered {
                metadata,
                fetched_at: std::time::Instant::now(),
                refreshed_on_failure_at: None,
            }),
            http,
            config,
        })
    }

    pub(super) fn config(&self) -> &Config {
        &self.config
    }

    /// The OIDC client with current discovery metadata, refreshing it once [`METADATA_TTL`] has
    /// elapsed. A refresh failure logs a warning and falls back to the cached metadata.
    async fn client(&self) -> Result<Client, Refusal> {
        let stale = self.discovered.read().await.fetched_at.elapsed() >= METADATA_TTL;
        if stale {
            let _ = self.refresh_if_stale().await;
        }
        let metadata = self.discovered.read().await.metadata.clone();
        self.client_from(metadata)
    }

    /// Re-fetches discovery metadata (and its JWKS) once [`METADATA_TTL`] has elapsed.
    async fn refresh_if_stale(&self) -> bool {
        let mut guard = self.discovered.write().await;
        if guard.fetched_at.elapsed() < METADATA_TTL {
            return false;
        }
        self.fetch_into(&mut guard).await
    }

    /// Re-fetches discovery metadata after a token verification failure, rate-limited by
    /// [`REFRESH_COOLDOWN`] between on-demand refreshes so a key rotation right after startup still
    /// refreshes immediately while repeated bad tokens cannot hammer the provider.
    async fn refresh_on_failure(&self) -> bool {
        let mut guard = self.discovered.write().await;
        if guard.refreshed_on_failure_at.is_some_and(|at| at.elapsed() < REFRESH_COOLDOWN) {
            return false;
        }
        guard.refreshed_on_failure_at = Some(std::time::Instant::now());
        self.fetch_into(&mut guard).await
    }

    async fn fetch_into(&self, guard: &mut Discovered) -> bool {
        match fetch_metadata(&self.config.sign_in.issuer, &self.http).await {
            Ok(metadata) => {
                guard.metadata = metadata;
                guard.fetched_at = std::time::Instant::now();
                true
            }
            Err(error) => {
                tracing::warn!(issuer = %self.config.sign_in.issuer, %error, "refreshing OIDC discovery metadata failed");
                false
            }
        }
    }

    fn client_from(&self, metadata: CoreProviderMetadata) -> Result<Client, Refusal> {
        let redirect = RedirectUrl::new(format!("{}/auth/callback", self.config.public_url))
            .map_err(|error| Refusal::internal(&format!("DOWNBEAT_CONSOLE_URL makes no callback URL: {error}")))?;
        Ok(CoreClient::from_provider_metadata(
            metadata,
            ClientId::new(self.config.sign_in.client_id.clone()),
            Some(self.config.client_secret.clone()),
        )
        .set_redirect_uri(redirect))
    }
}

async fn fetch_metadata(
    issuer: &str,
    http: &ProviderHttp,
) -> Result<CoreProviderMetadata, Box<dyn std::error::Error + Send + Sync>> {
    let issuer = IssuerUrl::new(issuer.to_owned())?;
    let metadata = CoreProviderMetadata::discover_async(issuer, http).await?;
    let listed = metadata.id_token_signing_alg_values_supported();
    if !listed.contains(&ACCEPTED_ALGORITHM) {
        let names: Vec<String> = listed.iter().map(algorithm_name).collect();
        return Err(format!(
            "it does not sign identity tokens with RS256, the console's one algorithm: it lists {}",
            names.join(", ")
        )
        .into());
    }
    Ok(metadata)
}

/// An algorithm's name as a JWS header gives it, such as `RS256`.
fn algorithm_name(algorithm: &CoreJwsSigningAlgorithm) -> String {
    serde_json::to_value(algorithm).ok().and_then(|name| name.as_str().map(str::to_owned)).unwrap_or_default()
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
}

/// The provider, or `None` in `DOWNBEAT_LOCAL` mode, which signs nobody in.
fn provider(console: &Console) -> Option<&Provider> {
    match &console.access {
        Access::SignIn(provider) => Some(provider),
        Access::Local { .. } => None,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct LoginQuery {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

/// `GET /auth/sign-in`: sends the browser to the identity provider, to come back to `return`.
pub(super) async fn login(
    State(console): State<Arc<Console>>,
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
    let client = match provider.client().await {
        Ok(client) => client,
        Err(refusal) => return refused(&refusal),
    };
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
    let cookie = session::seal_header(&console.cookie_key, provider.config(), SIGN_IN, &pending, SIGN_IN_LIFETIME);
    let mut response = Redirect::to(url.as_str()).into_response();
    response.headers_mut().append(header::SET_COOKIE, cookie);
    response
}

/// Only paths on this console, so the return address cannot send the browser elsewhere, and no
/// longer than [`MAX_RETURN_PATH`].
fn safe_return(path: Option<&str>) -> String {
    match path {
        // Browsers drop tabs and newlines when reading a URL, so "/\t/x" would become "//x".
        Some(path)
            if path.len() <= MAX_RETURN_PATH
                && path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains('\\')
                && !path.chars().any(char::is_control) =>
        {
            path.to_owned()
        }
        _ => "/".to_owned(),
    }
}

/// The provider's answer: a code, or an error (RFC 6749 §4.1.2.1), with the sign-in's `state`.
#[derive(Debug, Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /auth/callback`: checks the provider's answer and starts a session. The sign-in cookie is
/// cleared whatever the answer, so a callback cannot be used twice from the same browser.
pub(super) async fn callback(
    State(console): State<Arc<Console>>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Response {
    let Some(provider) = provider(&console) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let signed_in = match query {
        Ok(Query(query)) => sign_in(&console, &headers, provider, &query).await,
        Err(error) => Err(Refusal::logged(
            StatusCode::BAD_REQUEST,
            None,
            &format!("the callback's query could not be read: {error}"),
            "the identity provider's answer could not be read; try again",
        )),
    };
    let remove_sign_in = session::remove_header(provider.config(), SIGN_IN);
    let mut response = match signed_in {
        Ok((return_to, session_cookie)) => {
            let mut response = Redirect::to(&return_to).into_response();
            response.headers_mut().append(header::SET_COOKIE, session_cookie);
            response
        }
        Err(refusal) => refused(&refusal),
    };
    response.headers_mut().append(header::SET_COOKIE, remove_sign_in);
    response
}

async fn sign_in(
    console: &Console,
    headers: &HeaderMap,
    provider: &Provider,
    query: &CallbackQuery,
) -> Result<(String, HeaderValue), Refusal> {
    let config = provider.config();
    let Some(pending) =
        session::open::<SignInCookie>(headers, &console.cookie_key, config, SIGN_IN).filter(|pending| {
            query.state.as_deref() == Some(pending.state.as_str()) && now() - pending.created_at <= SIGN_IN_LIFETIME
        })
    else {
        return Err(Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the sign-in cookie is missing, expired or for another sign-in",
            "this sign-in has expired or was not started here; try again",
        ));
    };
    let code = code_of(query)?;
    let client = provider.client().await?;
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|error| Refusal::internal(&format!("the identity provider names no token endpoint: {error}")))?
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier))
        .request_async(&provider.http)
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
    // Checks the signature, issuer, audience, expiry and nonce. The client allows every algorithm
    // the provider lists unless told otherwise. On failure, refresh JWKS once (rate-limited) in
    // case the provider rotated its signing keys since discovery.
    let nonce = Nonce::new(pending.nonce);
    let verifier = client.id_token_verifier().set_allowed_algs([ACCEPTED_ALGORITHM]);
    let claims = match id_token.claims(&verifier, &nonce) {
        Ok(claims) => claims.clone(),
        Err(first_error) => {
            if provider.refresh_on_failure().await {
                let refreshed = provider.client().await?;
                let verifier = refreshed.id_token_verifier().set_allowed_algs([ACCEPTED_ALGORITHM]);
                id_token
                    .claims(&verifier, &nonce)
                    .map_err(|error| {
                        Refusal::logged(
                            StatusCode::UNAUTHORIZED,
                            None,
                            &format!("the identity token is not valid: {error}"),
                            "the identity token is not valid; try again",
                        )
                    })?
                    .clone()
            } else {
                return Err(Refusal::logged(
                    StatusCode::UNAUTHORIZED,
                    None,
                    &format!("the identity token is not valid: {first_error}"),
                    "the identity token is not valid; try again",
                ));
            }
        }
    };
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
    let groups = allowed_groups(&config.sign_in, groups_of(&id_token.to_string(), &config.sign_in.groups_claim));
    if !may_sign_in(&config.sign_in, &email, &groups) {
        return Err(Refusal::logged(
            StatusCode::FORBIDDEN,
            Some(&email),
            "not in an allowed domain or group",
            "you may not sign in to this console; ask its administrators",
        ));
    }
    let started = now();
    let cookie = SessionCookie { email, csrf_token: random_token(), issued_at: started, last_used_at: started };
    let header = session::send_header(&console.cookie_key, config, &cookie);
    tracing::info!(actor = cookie.email, action = "sign_in", "signed in");
    Ok((pending.return_to, header))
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

/// Whether the provider vouches for someone the console admits: an email in an allowed domain, in
/// any case, or a membership of an allowed group.
fn may_sign_in(sign_in: &SignIn, email: &str, allowed_groups: &[String]) -> bool {
    let domain_ok = email
        .rsplit_once('@')
        .is_some_and(|(_, domain)| sign_in.allowed_domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(domain)));
    domain_ok || !allowed_groups.is_empty()
}

/// The person's groups that the console's `allowed_groups` lists.
fn allowed_groups(sign_in: &SignIn, groups: Vec<String>) -> Vec<String> {
    groups.into_iter().filter(|group| sign_in.allowed_groups.contains(group)).collect()
}

/// The groups claim, read from the identity token's payload once its signature has been checked:
/// an array of strings, or one string, such as Google's Workspace domain claim `hd`.
fn groups_of(id_token: &str, claim: &str) -> Vec<String> {
    let payload = id_token.split('.').nth(1).and_then(|part| URL_SAFE_NO_PAD.decode(part).ok());
    let claims: serde_json::Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    match claims.get(claim) {
        Some(serde_json::Value::String(group)) => vec![group.clone()],
        Some(serde_json::Value::Array(groups)) => {
            groups.iter().filter_map(|group| group.as_str().map(str::to_owned)).collect()
        }
        _ => Vec::new(),
    }
}

/// The page that says why a sign-in was refused, with its status.
fn refused(refusal: &Refusal) -> Response {
    let page = components::plain_page("Sign-in refused", &refusal.message, Some(("/auth/sign-in", "Try again")));
    (refusal.status, page).into_response()
}

/// `POST /auth/sign-out`: tells the browser to drop the session, when the form carries its CSRF
/// token. A copy of the cookie kept elsewhere stays valid until it expires.
pub(super) async fn logout(State(console): State<Arc<Console>>, headers: HeaderMap, fields: Fields) -> Response {
    let Some(provider) = provider(&console) else {
        return Redirect::to("/").into_response();
    };
    let config = provider.config();
    if let Some(session) = session::open::<SessionCookie>(&headers, &console.cookie_key, config, SESSION) {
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

/// `GET /auth/signed-out`: where signing out ends, rather than at a page that would sign the person
/// straight back in through the provider.
pub(super) async fn signed_out() -> Response {
    components::plain_page("Signed out", "You have signed out of the console.", Some(("/", "Sign in"))).into_response()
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
        assert_eq!(safe_return(Some("/\\evil.example")), "/");
        assert_eq!(safe_return(None), "/");
        let long = format!("/runs?input={}", "x".repeat(MAX_RETURN_PATH));
        assert_eq!(safe_return(Some(&long)), "/", "a return path longer than the cap");
    }

    #[test]
    fn an_allowed_domain_in_any_case_or_an_allowed_group_admits() {
        let sign_in = SignIn {
            issuer: "https://id.example.com".to_owned(),
            issuer_loopback_http: false,
            client_id: "console".to_owned(),
            allowed_domains: vec!["Example.com".to_owned()],
            allowed_groups: vec!["operators".to_owned()],
            groups_claim: "groups".to_owned(),
        };
        assert!(may_sign_in(&sign_in, "asha@example.COM", &[]));
        assert!(!may_sign_in(&sign_in, "mallory@elsewhere.org", &[]));
        let groups = allowed_groups(&sign_in, vec!["operators".to_owned(), "everyone".to_owned()]);
        assert_eq!(groups, ["operators"], "only the groups the console lists are kept");
        assert!(may_sign_in(&sign_in, "contractor@elsewhere.org", &groups));
        assert!(!may_sign_in(&sign_in, "contractor@elsewhere.org", &allowed_groups(&sign_in, vec!["admins".into()])));
    }

    #[test]
    fn the_groups_claim_is_an_array_or_one_string() {
        let token =
            |claims: serde_json::Value| format!("header.{}.signature", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let groups = token(serde_json::json!({"groups": ["operators", 7, "admins"]}));
        assert_eq!(groups_of(&groups, "groups"), ["operators", "admins"], "non-strings are skipped");
        let workspace = token(serde_json::json!({"hd": "example.com"}));
        assert_eq!(groups_of(&workspace, "hd"), ["example.com"]);
        assert!(groups_of(&workspace, "groups").is_empty(), "a missing claim is no groups");
        assert!(groups_of(&token(serde_json::json!({"hd": 1})), "hd").is_empty(), "nor is another type");
        assert!(groups_of("not a token", "groups").is_empty());
    }
}
