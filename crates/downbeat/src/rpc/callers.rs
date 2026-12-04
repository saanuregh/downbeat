//! The callers file, given with `--callers`: each program that may call the RPC, by name and the
//! SHA-256 of its key, so the scheduler never holds a key itself.
//!
//! ```toml
//! [[caller]]
//! name = "billing"
//! key_sha256 = "<64 hex digits, as `keygen` prints them>"
//! ```
//!
//! A file in the format of earlier versions, with an `audience` and callers that sign tokens
//! (`keys`, `max_scope`, `acts_for_people`), is refused with a message naming this format.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::LOCAL_DEVELOPMENT_KEY;
use crate::process_error::ProcessError;

/// How many random bytes a new key holds.
const KEY_BYTES: usize = 32;

/// The callers the RPC accepts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Callers(Vec<Caller>);

/// A caller and the hash of its key. The hash is not secret, but `Debug` shows only the name.
#[derive(Clone)]
struct Caller {
    name: String,
    key_sha256: [u8; 32],
}

impl std::fmt::Debug for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caller").field("name", &self.name).finish_non_exhaustive()
    }
}

impl Callers {
    /// The one caller `--local` trusts, `local`, with [`LOCAL_DEVELOPMENT_KEY`].
    pub(crate) fn local() -> Callers {
        Callers(vec![Caller { name: "local".to_owned(), key_sha256: sha256(LOCAL_DEVELOPMENT_KEY) }])
    }

    /// The name of the caller whose key this is. Every caller's hash is compared in full, so how
    /// long the check takes says nothing about which bytes matched.
    pub(crate) fn named_by_key(&self, key: &str) -> Option<&str> {
        let presented = sha256(key);
        self.0.iter().fold(None, |found, caller| {
            let same = caller.key_sha256.iter().zip(presented).fold(0_u8, |differ, (a, b)| differ | (a ^ b)) == 0;
            if same { Some(caller.name.as_str()) } else { found }
        })
    }
}

/// The file as written. The fields of the old format are read only to refuse them by name.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    audience: Option<IgnoredAny>,
    #[serde(default, rename = "caller")]
    callers: Vec<WrittenCaller>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenCaller {
    name: String,
    key_sha256: Option<String>,
    keys: Option<IgnoredAny>,
    max_scope: Option<IgnoredAny>,
    acts_for_people: Option<IgnoredAny>,
}

/// What the refusal of a file in the old format says to do instead.
const OLD_FORMAT: &str = "is in the format of earlier versions, whose callers signed tokens; give each caller \
    only a name and key_sha256 = \"<hex>\", as `keygen --name <name>` prints them, and leave out `audience`";

/// Reads the callers file at `path`.
pub(crate) fn read(path: &Path) -> Result<Callers, ProcessError> {
    let text = std::fs::read_to_string(path)
        .map_err(|source| ProcessError::io(format!("reading {}", path.display()), source))?;
    parse(&text, path)
}

/// Reads the text of the callers file at `path`.
fn parse(text: &str, path: &Path) -> Result<Callers, ProcessError> {
    let written: Written =
        toml::from_str(text).map_err(|source| ProcessError::CallersFile { path: path.to_path_buf(), source })?;
    let refused = |message: String| ProcessError::Refused(format!("{}: {message}", path.display()));
    if written.audience.is_some() {
        return Err(refused(format!("the file {OLD_FORMAT}")));
    }
    let mut callers: Vec<Caller> = Vec::new();
    for entry in written.callers {
        let name = entry.name;
        if entry.keys.is_some() || entry.max_scope.is_some() || entry.acts_for_people.is_some() {
            return Err(refused(format!("caller {name} {OLD_FORMAT}")));
        }
        let Some(hex) = entry.key_sha256 else {
            return Err(refused(format!(
                "caller {name} has no key; add key_sha256 = \"<hex>\", as `keygen --name {name}` prints"
            )));
        };
        let key_sha256 = parse_hash(&hex)
            .ok_or_else(|| refused(format!("caller {name}'s key_sha256 is not the 64 hex digits `keygen` prints")))?;
        if let Some(other) = callers.iter().find(|caller| caller.key_sha256 == key_sha256) {
            return Err(refused(format!("callers {} and {name} have the same key", other.name)));
        }
        if callers.iter().any(|caller| caller.name == name) {
            return Err(refused(format!("caller {name} is listed twice")));
        }
        callers.push(Caller { name, key_sha256 });
    }
    Ok(Callers(callers))
}

/// A callers-file entry, as `keygen` writes it.
#[derive(Serialize)]
struct Entry<'a> {
    caller: [EntryCaller<'a>; 1],
}

#[derive(Serialize)]
struct EntryCaller<'a> {
    name: &'a str,
    key_sha256: String,
}

/// A new caller's key, and the callers-file entry that trusts it under `name`.
pub(crate) fn new_caller(name: &str) -> (String, String) {
    let mut bytes = [0_u8; KEY_BYTES];
    rand::fill(&mut bytes);
    let key = URL_SAFE_NO_PAD.encode(bytes);
    let entry = Entry { caller: [EntryCaller { name, key_sha256: hex::encode(sha256(&key)) }] };
    let entry = toml::to_string(&entry).expect("a table of two strings is TOML");
    (key, entry)
}

fn sha256(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex.trim()).ok()?;
    bytes.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_callers_entry_trusts_its_key_and_no_other() {
        let (key, entry) = new_caller("billing \"east\"");
        let callers = parse(&entry, Path::new("callers.toml")).unwrap();
        assert_eq!(callers.named_by_key(&key), Some("billing \"east\""), "{entry}");
        assert_eq!(callers.named_by_key(&format!("{key}x")), None);
        assert_eq!(Callers::local().named_by_key(LOCAL_DEVELOPMENT_KEY), Some("local"));
    }
}
