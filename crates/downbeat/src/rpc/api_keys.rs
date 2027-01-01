//! The API keys the RPC trusts, given in `DOWNBEAT_API_KEYS`: each program that
//! may call the RPC, by name and the SHA-256 of its key, so the server never holds a key itself.
//!
//! ```text
//! DOWNBEAT_API_KEYS=billing=<64 hex digits>,portal=<64 hex digits>
//! ```
//!
//! `keygen --name <name>` prints a new key and its item. The audit records a call under its key's
//! name.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use super::LOCAL_DEVELOPMENT_KEY;
use crate::env;

/// How many random bytes a new key holds.
const KEY_BYTES: usize = 32;

/// The API keys the RPC accepts.
#[derive(Debug, Clone, Default)]
pub(crate) struct ApiKeys(Vec<ApiKey>);

/// An API key's name and the hash of the key. The hash is not secret, but `Debug` shows only the
/// name.
#[derive(Clone)]
struct ApiKey {
    name: String,
    key_sha256: [u8; 32],
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKey").field("name", &self.name).finish_non_exhaustive()
    }
}

impl ApiKeys {
    /// The one key `DOWNBEAT_LOCAL` trusts, named `local`: [`LOCAL_DEVELOPMENT_KEY`].
    pub(crate) fn local() -> ApiKeys {
        ApiKeys(vec![ApiKey { name: "local".to_owned(), key_sha256: sha256(LOCAL_DEVELOPMENT_KEY) }])
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The names of all configured API keys.
    pub(crate) fn names(&self) -> Vec<&str> {
        self.0.iter().map(|key| key.name.as_str()).collect()
    }

    /// The name of the API key this is. Every hash is compared in full, so how long the check
    /// takes says nothing about which bytes matched.
    pub(crate) fn named_by_key(&self, key: &str) -> Option<&str> {
        let presented = sha256(key);
        self.0.iter().fold(None, |found, api_key| {
            let differ = api_key.key_sha256.iter().zip(presented).fold(0_u8, |acc, (a, b)| acc | (a ^ b));
            if std::hint::black_box(differ) == 0 { Some(api_key.name.as_str()) } else { found }
        })
    }
}

/// Reads the API keys from `text`, as `DOWNBEAT_API_KEYS` holds them: `name=<sha256>` items
/// separated by commas. Whitespace around an item and empty items are ignored. A refusal never
/// shows an item or a hash, because a key pasted by mistake in its place is a secret.
pub(crate) fn parse(text: &str) -> Result<ApiKeys, String> {
    let refused = |message: String| format!("{}: {message}", env::API_KEYS);
    let mut keys: Vec<ApiKey> = Vec::new();
    for (index, item) in text.split(',').map(str::trim).filter(|item| !item.is_empty()).enumerate() {
        let number = index + 1;
        let Some((name, hex)) = item.split_once('=') else {
            return Err(refused(format!(
                "item {number} is not name=<sha256>; list each API key as name=<64 hex digits>, separated by commas, \
                 as `keygen --name <name>` prints it"
            )));
        };
        let (name, hex) = (name.trim(), hex.trim());
        if name.is_empty() {
            return Err(refused(format!("item {number} has no name before its `=`")));
        }
        if hex.is_empty() {
            return Err(refused(format!(
                "API key {name} has no hash; give the one `keygen --name {name}` prints after its `=`"
            )));
        }
        let key_sha256 = parse_hash(hex)
            .ok_or_else(|| refused(format!("API key {name}'s hash is not the 64 hex digits `keygen` prints")))?;
        if keys.iter().any(|key| key.name == name) {
            return Err(refused(format!("API key {name} is listed twice")));
        }
        if let Some(other) = keys.iter().find(|key| key.key_sha256 == key_sha256) {
            return Err(refused(format!("API keys {} and {name} have the same hash", other.name)));
        }
        keys.push(ApiKey { name: name.to_owned(), key_sha256 });
    }
    Ok(ApiKeys(keys))
}

/// A new API key, and the `name=<sha256>` item of `DOWNBEAT_API_KEYS` that trusts it under `name`.
pub(crate) fn new_key(name: &str) -> Result<(String, String), String> {
    if name.is_empty() || name.trim() != name || name.contains([',', '=']) {
        return Err(format!(
            "the name {name:?} would not read back from {}: give one without a comma or `=`, and no space at either end",
            env::API_KEYS
        ));
    }
    let mut bytes = [0_u8; KEY_BYTES];
    rand::fill(&mut bytes);
    let key = URL_SAFE_NO_PAD.encode(bytes);
    let item = format!("{name}={}", hex::encode(sha256(&key)));
    Ok((key, item))
}

fn sha256(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex).ok()?;
    bytes.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_api_key_is_trusted_and_no_other() {
        let (key, item) = new_key("billing \"east\"").unwrap();
        let keys = parse(&item).unwrap();
        assert_eq!(keys.named_by_key(&key), Some("billing \"east\""), "{item}");
        assert_eq!(keys.named_by_key(&format!("{key}x")), None);
        assert_eq!(ApiKeys::local().named_by_key(LOCAL_DEVELOPMENT_KEY), Some("local"));
        for name in ["", " billing", "billing,east", "billing=east"] {
            assert!(new_key(name).is_err(), "{name:?} is accepted");
        }
    }

    #[test]
    fn items_are_trimmed_and_each_name_and_hash_listed_once() {
        let (a, b) = ("ab".repeat(32), "CD".repeat(32));
        let keys = parse(&format!(" billing = {a} ,, portal={b},")).unwrap();
        assert_eq!(keys.0.iter().map(|key| key.name.as_str()).collect::<Vec<_>>(), ["billing", "portal"]);
        assert!(parse("").unwrap().is_empty());
        assert!(parse(" , ").unwrap().is_empty());
        for (text, refusal) in [
            (format!("billing={a},{b}"), "item 2 is not name=<sha256>"),
            (format!("={a}"), "item 1 has no name"),
            ("billing=".to_owned(), "API key billing has no hash"),
            ("billing=abc".to_owned(), "API key billing's hash is not the 64 hex digits"),
            (format!("billing={a}00"), "API key billing's hash is not the 64 hex digits"),
            (format!("billing={a},billing={b}"), "API key billing is listed twice"),
            (format!("billing={a},portal={}", a.to_uppercase()), "API keys billing and portal have the same hash"),
        ] {
            let error = parse(&text).unwrap_err();
            assert!(error.starts_with("DOWNBEAT_API_KEYS: ") && error.contains(refusal), "{text}: {error}");
            assert!(!error.contains(&a) && !error.contains(&b), "the refusal shows a hash: {error}");
        }
    }
}
