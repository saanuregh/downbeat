//! Signing in with OpenID Connect, which starts a session (`session.rs`), and signing out.
//!
//! Sign-in is the authorization-code flow with PKCE (`S256`), `state` and `nonce` (RFC 9700). What
//! the callback must check waits in the `__Host-downbeat_sign_in` cookie for ten minutes, encrypted
//! like the session cookie. Whoever the provider vouches for, with a verified email in an allowed
//! domain or a membership of an allowed group, may do everything in the console.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreJwsSigningAlgorithm, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, IssuerUrl, Nonce,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use serde::{Deserialize, Serialize};
use topcoat::context::{Cx, context};
use topcoat::router::error::{not_found, see_other};
use topcoat::router::response::{IntoResponse, Response};
use topcoat::router::{StatusCode, query_params, route};

use super::config::{Config, SignIn};
use super::forms::Fields;
use super::provider_http::ProviderHttp;
use super::session::{self, CSRF_FIELD, SESSION, SIGN_IN, SessionCookie, now, random_token};
use super::{Access, Console, Error, components};

/// How long a sign-in may take, in seconds.
const SIGN_IN_LIFETIME: i64 = 600;

/// The algorithms an identity token may be signed with. ES256 and EdDSA are left out as suspect,
/// shared-secret and unsigned tokens as forgeable, and ES512 because openidconnect cannot check it.
const ACCEPTED_ALGORITHMS: [CoreJwsSigningAlgorithm; 7] = [
    CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
    CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha384,
    CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha512,
    CoreJwsSigningAlgorithm::RsaSsaPssSha256,
    CoreJwsSigningAlgorithm::RsaSsaPssSha384,
    CoreJwsSigningAlgorithm::RsaSsaPssSha512,
    CoreJwsSigningAlgorithm::EcdsaP384Sha384,
];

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

/// The identity provider, discovered at start, and the console's settings.
pub(crate) struct Provider {
    metadata: CoreProviderMetadata,
    /// The signature algorithms the provider says it signs identity tokens with that the console
    /// accepts.
    algorithms: Vec<CoreJwsSigningAlgorithm>,
    http: ProviderHttp,
    config: Config,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("issuer", &self.config.sign_in.issuer)
            .field("algorithms", &self.algorithms)
            .finish_non_exhaustive()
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
        let http = ProviderHttp::new().map_err(|error| discovery(error.into()))?;
        let issuer = IssuerUrl::new(sign_in.issuer.clone()).map_err(|error| discovery(error.into()))?;
        let metadata =
            CoreProviderMetadata::discover_async(issuer, &http).await.map_err(|error| discovery(error.into()))?;
        let listed = metadata.id_token_signing_alg_values_supported();
        let algorithms: Vec<CoreJwsSigningAlgorithm> =
            listed.iter().filter(|algorithm| ACCEPTED_ALGORITHMS.contains(*algorithm)).cloned().collect();
        if algorithms.is_empty() {
            let names: Vec<String> = listed.iter().map(algorithm_name).collect();
            return Err(discovery(
                format!(
                    "it signs identity tokens with no algorithm the console accepts: it lists {}",
                    names.join(", ")
                )
                .into(),
            ));
        }
        Ok(Provider { metadata, algorithms, http, config })
    }

    pub(super) fn config(&self) -> &Config {
        &self.config
    }

    fn client(&self) -> Result<Client, Refusal> {
        let redirect = RedirectUrl::new(format!("{}/auth/callback", self.config.public_url))
            .map_err(|error| Refusal::internal(format!("DOWNBEAT_CONSOLE_URL makes no callback URL: {error}")))?;
        Ok(CoreClient::from_provider_metadata(
            self.metadata.clone(),
            ClientId::new(self.config.sign_in.client_id.clone()),
            Some(self.config.client_secret.clone()),
        )
        .set_redirect_uri(redirect))
    }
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

    fn internal(message: String) -> Refusal {
        tracing::error!(%message, "a sign-in failed");
        Refusal { status: StatusCode::INTERNAL_SERVER_ERROR, message }
    }
}

/// The provider, or a 404 in `--local` mode, which signs nobody in.
fn provider(cx: &Cx) -> Option<&Provider> {
    match &context::<Console>(cx).access {
        Access::SignIn(provider) => Some(provider),
        Access::Local { .. } => None,
    }
}

#[topcoat::router::query_params(error = bad_request)]
struct LoginQuery {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

/// `GET /auth/sign-in`: sends the browser to the identity provider, to come back to `return`.
#[route(GET "/auth/sign-in")]
pub(super) async fn login(cx: &Cx) -> topcoat::Result<Response> {
    let return_to = safe_return(query_params::<LoginQuery>(cx)?.return_to.as_deref());
    let Some(provider) = provider(cx) else { return see_other(return_to).into_response(cx) };
    let client = match provider.client() {
        Ok(client) => client,
        Err(refusal) => return refused(cx, refusal).await,
    };
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, csrf, nonce) = client
        .authorize_url(CoreAuthenticationFlow::AuthorizationCode, CsrfToken::new_random, Nonce::new_random)
        .add_scope(Scope::new("email".to_owned()))
        .add_scope(Scope::new("profile".to_owned()))
        .set_pkce_challenge(challenge)
        .url();
    let mut pending = SignInCookie {
        state: csrf.secret().clone(),
        pkce_verifier: verifier.secret().clone(),
        nonce: nonce.secret().clone(),
        return_to,
        created_at: now(),
    };
    // Only a very long return path makes the cookie too large to keep; then sign-in ends at the
    // overview instead.
    if session::seal(cx, provider.config(), SIGN_IN, &pending, SIGN_IN_LIFETIME).is_err() {
        "/".clone_into(&mut pending.return_to);
        session::seal(cx, provider.config(), SIGN_IN, &pending, SIGN_IN_LIFETIME)
            .expect("a sign-in cookie returning to / fits in a cookie");
    }
    see_other(url.as_str()).into_response(cx)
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

/// The provider's answer: a code, or an error (RFC 6749 §4.1.2.1), with the sign-in's `state`.
#[topcoat::router::query_params(error = bad_request)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /auth/callback`: checks the provider's answer and starts a session. The sign-in cookie is
/// cleared whatever the answer, so a callback cannot be used twice from the same browser.
#[route(GET "/auth/callback")]
pub(super) async fn callback(cx: &Cx) -> topcoat::Result<Response> {
    let provider = provider(cx).ok_or_else(not_found)?;
    let signed_in = match query_params::<CallbackQuery>(cx) {
        Ok(query) => sign_in(cx, provider, query).await,
        Err(error) => Err(Refusal::logged(
            StatusCode::BAD_REQUEST,
            None,
            &format!("the callback's query could not be read: {error}"),
            "the identity provider's answer could not be read; try again",
        )),
    };
    session::remove(cx, provider.config(), SIGN_IN);
    match signed_in {
        Ok(return_to) => see_other(return_to).into_response(cx),
        Err(refusal) => refused(cx, refusal).await,
    }
}

async fn sign_in(cx: &Cx, provider: &Provider, query: &CallbackQuery) -> Result<String, Refusal> {
    let config = provider.config();
    let Some(pending) = session::open::<SignInCookie>(cx, config, SIGN_IN).filter(|pending| {
        query.state.as_deref() == Some(pending.state.as_str()) && now() - pending.created_at <= SIGN_IN_LIFETIME
    }) else {
        return Err(Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the sign-in cookie is missing, expired or for another sign-in",
            "this sign-in has expired or was not started here; try again",
        ));
    };
    let code = code_of(query)?;
    let client = provider.client()?;
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|error| Refusal::internal(format!("the identity provider names no token endpoint: {error}")))?
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier))
        .request_async(&provider.http)
        .await
        .map_err(|error| {
            Refusal::logged(
                StatusCode::UNAUTHORIZED,
                None,
                "the identity provider refused the code",
                format!("the identity provider refused the sign-in: {error}"),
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
    // Checks the signature, issuer, audience, expiry and nonce.
    let verifier = client.id_token_verifier().set_allowed_algs(provider.algorithms.clone());
    let claims = id_token.claims(&verifier, &Nonce::new(pending.nonce)).map_err(|error| {
        Refusal::logged(
            StatusCode::UNAUTHORIZED,
            None,
            "the identity token is not valid",
            format!("the identity token is not valid: {error}"),
        )
    })?;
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
    let name =
        claims.name().and_then(|names| names.get(None)).map_or_else(|| email.clone(), |name| name.as_str().to_owned());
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
    let cookie =
        SessionCookie { email, name, groups, csrf_token: random_token(), issued_at: started, last_used_at: started };
    // A browser silently drops a larger cookie, which would send the person round sign-in forever.
    if session::send(cx, config, &cookie).is_err() {
        return Err(Refusal::logged(
            StatusCode::FORBIDDEN,
            Some(&cookie.email),
            "the session does not fit in a cookie",
            "your name and groups are too long to keep in this console's session; ask its administrators",
        ));
    }
    tracing::info!(actor = cookie.email, action = "sign_in", "signed in");
    Ok(pending.return_to)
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

/// The person's groups that the console's `allowed_groups` lists: all the session keeps.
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
async fn refused(cx: &Cx, refusal: Refusal) -> topcoat::Result<Response> {
    let page =
        components::plain_page(cx, "Sign-in refused", &refusal.message, Some(("/auth/sign-in", "Try again"))).await?;
    (refusal.status, page).into_response(cx)
}

/// `POST /auth/sign-out`: tells the browser to drop the session, when the form carries its CSRF
/// token. A copy of the cookie kept elsewhere stays valid until it expires.
#[route(POST "/auth/sign-out")]
pub(super) async fn logout(cx: &Cx, fields: Fields) -> topcoat::Result<Response> {
    let Some(provider) = provider(cx) else { return see_other("/").into_response(cx) };
    let config = provider.config();
    if let Some(session) = session::open::<SessionCookie>(cx, config, SESSION) {
        if fields.get(CSRF_FIELD) != Some(session.csrf_token.as_str()) {
            return (
                StatusCode::FORBIDDEN,
                "signing out needs this session's CSRF token; reload the page and try again",
            )
                .into_response(cx);
        }
        tracing::info!(actor = session.email, action = "sign_out", "signed out");
    }
    session::remove(cx, config, SESSION);
    see_other("/auth/signed-out").into_response(cx)
}

/// `GET /auth/signed-out`: where signing out ends, rather than at a page that would sign the person
/// straight back in through the provider.
#[route(GET "/auth/signed-out")]
pub(super) async fn signed_out(cx: &Cx) -> topcoat::Result<Response> {
    let page =
        components::plain_page(cx, "Signed out", "You have signed out of the console.", Some(("/", "Sign in"))).await?;
    page.into_response(cx)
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
    }

    #[test]
    fn an_allowed_domain_in_any_case_or_an_allowed_group_admits() {
        let sign_in = SignIn {
            issuer: "https://id.example.com".to_owned(),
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
