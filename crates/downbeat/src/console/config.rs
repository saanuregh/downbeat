//! The console file (`--console <file>`): where people reach the console, how they sign in, and
//! how long a session lasts. Secrets (the client secret, the cookie key) come from the environment,
//! never from this file. Whoever the sign-in admits may do everything in the console.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use serde::Deserialize;

use super::Error;

/// The console's settings, read and checked.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    /// The address people reach the console at, without a trailing `/`; sign-in redirects back
    /// to it.
    pub(crate) public_url: String,
    pub(crate) sign_in: SignIn,
    /// The environment variable holding the key the console's cookies are encrypted with.
    pub(crate) cookie_key_env: String,
    pub(crate) session_idle: Duration,
    pub(crate) session_absolute: Duration,
    /// Whether the public URL is plain `http` on this machine, where browsers would not keep a
    /// `Secure` cookie everywhere, so the session cookie goes without `Secure` and its `__Host-`
    /// prefix.
    pub(crate) loopback_http: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignIn {
    /// The identity provider's issuer URL; its configuration is discovered from there.
    pub(crate) issuer: String,
    pub(crate) client_id: String,
    /// The environment variable holding the client secret.
    pub(crate) client_secret_env: String,
    /// People with an email in these domains may sign in.
    #[serde(default)]
    pub(crate) allowed_domains: Vec<String>,
    /// People in these provider groups may sign in.
    #[serde(default)]
    pub(crate) allowed_groups: Vec<String>,
    /// The claim of the identity token that lists a person's groups.
    #[serde(default = "groups_claim")]
    pub(crate) groups_claim: String,
}

fn groups_claim() -> String {
    "groups".to_owned()
}

/// The file, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    public_url: String,
    sign_in: SignIn,
    cookie_key_env: String,
    #[serde(default = "idle_hours")]
    session_idle_hours: u64,
    #[serde(default = "absolute_hours")]
    session_absolute_hours: u64,
}

fn idle_hours() -> u64 {
    12
}

fn absolute_hours() -> u64 {
    7 * 24
}

/// The bytes of a cookie key.
const COOKIE_KEY_BYTES: usize = 64;

impl Config {
    pub(crate) fn from_file(path: &Path) -> Result<Config, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Read { path: path.to_path_buf(), source })?;
        let file: File = toml::from_str(&text).map_err(|source| Error::Parse { path: path.to_path_buf(), source })?;
        let refused = |message: String| Error::Refused { path: PathBuf::from(path), message };
        let public_url = openidconnect::url::Url::parse(&file.public_url)
            .map_err(|error| refused(format!("public_url {} is not a URL: {error}", file.public_url)))?;
        let loopback = public_url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        let loopback_http = public_url.scheme() == "http" && loopback;
        if public_url.scheme() != "https" && !loopback_http {
            return Err(refused(
                "public_url must be https: the session cookie is only sent over an encrypted connection".to_owned(),
            ));
        }
        if file.sign_in.allowed_domains.is_empty() && file.sign_in.allowed_groups.is_empty() {
            return Err(refused(
                "sign_in needs allowed_domains or allowed_groups: otherwise anyone the provider knows could sign in"
                    .to_owned(),
            ));
        }
        Ok(Config {
            public_url: file.public_url.trim_end_matches('/').to_owned(),
            sign_in: file.sign_in,
            cookie_key_env: file.cookie_key_env,
            session_idle: Duration::from_hours(file.session_idle_hours),
            session_absolute: Duration::from_hours(file.session_absolute_hours),
            loopback_http,
        })
    }

    /// The key the console's cookies are encrypted with, from `cookie_key_env`.
    pub(crate) fn cookie_key(&self) -> Result<cookie::Key, Error> {
        let variable = &self.cookie_key_env;
        let text: String = secret_from_env(variable)?.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        // The decoder's own error names the offending byte, which is part of the secret.
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|_| Error::Secret { variable: variable.clone(), problem: format!("is not base64; {KEY_HINT}") })?;
        if bytes.len() != COOKIE_KEY_BYTES {
            return Err(Error::Secret {
                variable: variable.clone(),
                problem: format!(
                    "must hold {COOKIE_KEY_BYTES} random bytes in base64, not {}; {KEY_HINT}",
                    bytes.len()
                ),
            });
        }
        Ok(cookie::Key::from(&bytes))
    }
}

/// How to make a cookie key, for the refusals above.
const KEY_HINT: &str = "`openssl rand -base64 64` prints a key";

/// A secret from the environment. The error never carries the value: `VarError`'s own text quotes
/// a value that is not UTF-8.
pub(crate) fn secret_from_env(variable: &str) -> Result<String, Error> {
    std::env::var(variable).map_err(|error| Error::Secret {
        variable: variable.to_owned(),
        problem: match error {
            std::env::VarError::NotPresent => "is not set".to_owned(),
            std::env::VarError::NotUnicode(_) => "is not valid UTF-8".to_owned(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::Config;

    /// Writes this console file in a fresh directory and reads it.
    fn read_text(text: &str) -> Result<Config, super::Error> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "console-config-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("console.toml");
        std::fs::write(&path, text).unwrap();
        let config = Config::from_file(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        config
    }

    /// A console file with this `public_url`, these top-level lines, and this text after the
    /// `[sign_in]` table's fields.
    fn read(public_url: &str, top: &str, sign_in: &str) -> Result<Config, super::Error> {
        read_text(&format!(
            "public_url = \"{public_url}\"\ncookie_key_env = \"CONSOLE_COOKIE_KEY\"\n{top}\n[sign_in]\n\
             issuer = \"https://id.example.com\"\nclient_id = \"console\"\nclient_secret_env = \"CONSOLE_SECRET\"\n\
             {sign_in}\n"
        ))
    }

    const BY_DOMAIN: &str = "allowed_domains = [\"example.com\"]";

    #[test]
    fn public_url_must_be_https_or_http_on_a_loopback_host() {
        for accepted in
            ["https://console.example.com", "http://localhost:7401", "http://127.0.0.1:7401", "http://[::1]:7401"]
        {
            assert!(read(accepted, "", BY_DOMAIN).is_ok(), "{accepted} is refused");
        }
        assert!(!read("https://console.example.com/", "", BY_DOMAIN).unwrap().loopback_http);
        let local = read("http://127.0.0.1:7401/", "", BY_DOMAIN).unwrap();
        assert!(local.loopback_http);
        assert_eq!(local.public_url, "http://127.0.0.1:7401", "the trailing slash is dropped");
        for refused in ["http://console.example.com", "http://10.0.0.5:7401", "ftp://console.example.com"] {
            let error = read(refused, "", BY_DOMAIN).expect_err(refused).to_string();
            assert!(error.contains("public_url must be https"), "{refused}: {error}");
        }
    }

    #[test]
    fn someone_must_be_allowed_to_sign_in() {
        let error = read("https://console.example.com", "", "").unwrap_err().to_string();
        assert!(error.contains("sign_in needs allowed_domains or allowed_groups"), "{error}");
        assert!(read("https://console.example.com", "", "allowed_groups = [\"ops\"]").is_ok());
    }

    #[test]
    fn settings_of_the_separate_console_are_refused() {
        for (top, field) in [
            ("listen = \"127.0.0.1:7401\"", "listen"),
            ("first_administrators = [\"boss@example.com\"]", "first_administrators"),
            ("[[scheduler]]\nname = \"prod\"", "scheduler"),
            ("[[grant]]\nscheduler = \"prod\"", "grant"),
        ] {
            let error = read("https://console.example.com", top, BY_DOMAIN).unwrap_err();
            let error = format!("{error}: {}", std::error::Error::source(&error).map_or_default(ToString::to_string));
            assert!(error.contains(&format!("unknown field `{field}`")), "{top}: {error}");
        }
    }
}
