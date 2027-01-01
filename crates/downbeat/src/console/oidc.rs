//! OpenID Connect provider metadata caching, JWKS key-rotation refresh, single-use sign-in state
//! tracking, and ID-token group claim extraction.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openidconnect::core::{CoreClient, CoreJwsSigningAlgorithm, CoreProviderMetadata};
use openidconnect::{ClientId, EndpointMaybeSet, EndpointNotSet, EndpointSet, IssuerUrl, RedirectUrl};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

use super::Error;
use super::config::Config;
use super::provider_http::ProviderHttp;
use super::session::now;

/// How long discovered provider metadata (including JWKS) is cached before re-fetching.
const METADATA_TTL: Duration = Duration::from_secs(300);

/// Maximum number of consumed sign-in `state` values retained in memory (pruned after
/// `SIGN_IN_LIFETIME`). Caps memory usage even under a sign-in flood.
const MAX_CONSUMED_STATES: usize = 10_000;

/// Asymmetric signing algorithms the console accepts for identity tokens: excludes symmetric
/// shared-secret algorithms (`HS*`, which could be forged with the client secret) and `none`.
pub(super) const ACCEPTED_ALGORITHMS: [CoreJwsSigningAlgorithm; 3] = [
    CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
    CoreJwsSigningAlgorithm::EcdsaP256Sha256,
    CoreJwsSigningAlgorithm::EdDsa,
];

struct CachedMetadata {
    metadata: CoreProviderMetadata,
    fetched_at: Instant,
}

/// The identity provider, its cached discovery metadata/JWKS, and consumed callback `state` tokens.
pub(crate) struct Provider {
    metadata: RwLock<CachedMetadata>,
    /// Coalesces concurrent metadata refreshes so a TTL expiry or key rotation triggers one fetch.
    refresh_lock: AsyncMutex<()>,
    consumed_states: Mutex<HashMap<String, i64>>,
    issuer_host: String,
    http: ProviderHttp,
    config: Config,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider").field("issuer", &self.config.sign_in.issuer).finish_non_exhaustive()
    }
}

pub(super) type Client =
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
        let issuer_host = metadata.issuer().url().host_str().unwrap_or("identity provider").to_owned();
        Ok(Provider {
            metadata: RwLock::new(CachedMetadata { metadata, fetched_at: Instant::now() }),
            refresh_lock: AsyncMutex::new(()),
            consumed_states: Mutex::new(HashMap::new()),
            issuer_host,
            http,
            config,
        })
    }

    pub(super) fn config(&self) -> &Config {
        &self.config
    }

    pub(super) fn http(&self) -> &ProviderHttp {
        &self.http
    }

    pub(super) fn issuer_host(&self) -> &str {
        &self.issuer_host
    }

    /// Returns the currently cached metadata without performing network I/O (used for authorize
    /// redirects where startup discovery is sufficient).
    pub(super) async fn cached_metadata(&self) -> CoreProviderMetadata {
        self.metadata.read().await.metadata.clone()
    }

    /// Returns cached metadata when fresh within [`METADATA_TTL`], otherwise refreshes once across
    /// concurrent callers.
    pub(super) async fn current_metadata(
        &self,
    ) -> Result<(CoreProviderMetadata, Instant), Box<dyn std::error::Error + Send + Sync>> {
        let fetched_at = {
            let guard = self.metadata.read().await;
            if guard.fetched_at.elapsed() < METADATA_TTL {
                return Ok((guard.metadata.clone(), guard.fetched_at));
            }
            guard.fetched_at
        };
        self.refresh_metadata_if_unchanged(fetched_at).await
    }

    /// Refreshes discovery metadata and JWKS once if no other caller has refreshed since
    /// `stale_fetched_at`. Used on TTL expiry and on signature verification failure after key
    /// rotation.
    pub(super) async fn refresh_metadata_if_unchanged(
        &self,
        stale_fetched_at: Instant,
    ) -> Result<(CoreProviderMetadata, Instant), Box<dyn std::error::Error + Send + Sync>> {
        let _refreshing = self.refresh_lock.lock().await;
        {
            let guard = self.metadata.read().await;
            if guard.fetched_at != stale_fetched_at {
                return Ok((guard.metadata.clone(), guard.fetched_at));
            }
        }
        let fresh = fetch_metadata(&self.config.sign_in.issuer, &self.http).await?;
        let fetched_at = Instant::now();
        let mut guard = self.metadata.write().await;
        guard.metadata = fresh.clone();
        guard.fetched_at = fetched_at;
        Ok((fresh, fetched_at))
    }

    /// Marks `state` as consumed for single-use callback replay protection. Returns `false` if this
    /// `state` was already handled on this server, preventing repeated IdP token exchanges from a
    /// kept copy of the sign-in cookie.
    pub(super) fn consume_state(&self, state: &str, created_at: i64, lifetime: i64) -> bool {
        let mut consumed = self.consumed_states.lock().expect("consumed states lock");
        consume_state_in(&mut consumed, state, created_at, now(), lifetime, MAX_CONSUMED_STATES)
    }

    pub(super) fn client(&self, metadata: CoreProviderMetadata) -> Result<Client, String> {
        let redirect = RedirectUrl::new(format!("{}/auth/callback", self.config.public_url))
            .map_err(|error| format!("DOWNBEAT_CONSOLE_URL makes no callback URL: {error}"))?;
        Ok(CoreClient::from_provider_metadata(
            metadata,
            ClientId::new(self.config.sign_in.client_id.clone()),
            Some(self.config.client_secret.clone()),
        )
        .set_redirect_uri(redirect))
    }
}

fn consume_state_in(
    consumed: &mut HashMap<String, i64>,
    state: &str,
    created_at: i64,
    current_time: i64,
    lifetime: i64,
    cap: usize,
) -> bool {
    if consumed.contains_key(state) {
        return false;
    }
    consumed.retain(|_, &mut seen_at| current_time.saturating_sub(seen_at) <= lifetime);
    if consumed.len() >= cap
        && let Some(oldest) = consumed.iter().min_by_key(|(_, seen_at)| **seen_at).map(|(k, _)| k.clone())
    {
        consumed.remove(&oldest);
    }
    consumed.insert(state.to_owned(), created_at);
    true
}

async fn fetch_metadata(
    issuer: &str,
    http: &ProviderHttp,
) -> Result<CoreProviderMetadata, Box<dyn std::error::Error + Send + Sync>> {
    let issuer = IssuerUrl::new(issuer.to_owned())?;
    let metadata = CoreProviderMetadata::discover_async(issuer, http).await?;
    let listed = metadata.id_token_signing_alg_values_supported();
    if !listed.iter().any(|algorithm| ACCEPTED_ALGORITHMS.contains(algorithm)) {
        let names: Vec<String> = listed.iter().map(algorithm_name).collect();
        return Err(format!(
            "it does not sign identity tokens with RS256, ES256 or EdDSA: it lists {}",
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

/// The groups claim, read from the identity token's payload once its signature has been checked:
/// an array of strings, or one string, such as Google's Workspace domain claim `hd`. A claim
/// starting with `/` is resolved as an RFC 6901 JSON Pointer (for nested claims such as
/// `/realm_access/roles`); any other name is looked up as an exact top-level claim key.
pub(super) fn groups_of(id_token: &str, claim: &str) -> Vec<String> {
    let payload = id_token.split('.').nth(1).and_then(|part| URL_SAFE_NO_PAD.decode(part).ok());
    let claims: serde_json::Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let value = if claim.starts_with('/') { claims.pointer(claim) } else { claims.get(claim) };
    match value {
        Some(serde_json::Value::String(group)) => vec![group.clone()],
        Some(serde_json::Value::Array(groups)) => {
            groups.iter().filter_map(|group| group.as_str().map(str::to_owned)).collect()
        }
        _ => Vec::new(),
    }
}

/// Checks `claim` when it uses RFC 6901 JSON Pointer syntax (leading `/`). Refuses bare `"/"`
/// and any `~` not followed by `0` or `1`.
pub(super) fn validate_groups_claim(claim: &str) -> Result<(), String> {
    if !claim.starts_with('/') {
        return Ok(());
    }
    if claim == "/" {
        return Err("must name a claim path after '/' (for example `/realm_access/roles`)".to_owned());
    }
    let mut chars = claim.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return Err("contains an invalid JSON Pointer escape; use `~0` for `~` and `~1` for `/`".to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumed_states_reject_replays_prune_expired_and_stay_bounded() {
        let mut consumed = HashMap::new();
        assert!(consume_state_in(&mut consumed, "s1", 100, 100, 600, 2));
        assert!(!consume_state_in(&mut consumed, "s1", 100, 105, 600, 2), "replayed state is rejected");
        assert!(consume_state_in(&mut consumed, "s2", 110, 110, 600, 2));
        // At cap=2, inserting s3 evicts the oldest entry (s1) while keeping s2 and s3.
        assert!(consume_state_in(&mut consumed, "s3", 120, 120, 600, 2));
        assert_eq!(consumed.len(), 2);
        assert!(consumed.contains_key("s2") && consumed.contains_key("s3"));
        // After lifetime elapses, expired entries are pruned before insertion.
        assert!(consume_state_in(&mut consumed, "s4", 900, 900, 600, 2));
        assert_eq!(consumed.len(), 1);
        assert!(consumed.contains_key("s4"));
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

    #[test]
    fn groups_claim_supports_json_pointer_and_exact_top_level_keys() {
        let token =
            |claims: serde_json::Value| format!("header.{}.signature", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let nested = token(serde_json::json!({
            "realm_access": { "roles": ["operators", "viewers"] },
            "resource_access": { "my.app": { "roles": ["admins"] } },
            "a/b": { "c~d": ["escaped"] },
            "https://example.com/roles": ["auth0-ops"],
            "org.roles": "dotted-top-level",
        }));
        assert_eq!(groups_of(&nested, "/realm_access/roles"), ["operators", "viewers"]);
        assert_eq!(groups_of(&nested, "/resource_access/my.app/roles"), ["admins"]);
        assert_eq!(groups_of(&nested, "/a~1b/c~0d"), ["escaped"]);
        assert_eq!(groups_of(&nested, "https://example.com/roles"), ["auth0-ops"]);
        assert_eq!(groups_of(&nested, "org.roles"), ["dotted-top-level"]);
    }

    #[test]
    fn validate_groups_claim_refuses_invalid_json_pointers() {
        for valid in ["groups", "hd", "https://example.com/roles", "/realm_access/roles", "/a~1b/c~0d"] {
            assert!(validate_groups_claim(valid).is_ok(), "{valid:?} should be valid");
        }
        for invalid in ["/", "/a~2b", "/a~"] {
            assert!(validate_groups_claim(invalid).is_err(), "{invalid:?} should be refused");
        }
    }
}
