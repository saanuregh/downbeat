//! The console's settings, from `DOWNBEAT_CONSOLE_URL` and the variables beside it: where people
//! reach the console, how they sign in, and how long a session lasts. The two secrets, the client
//! secret and the cookie key, are never shown. Whoever the sign-in admits may do everything in the console.

use std::time::Duration;

use base64::Engine;
use openidconnect::ClientSecret;

use super::Error;
use crate::env;

/// The console's settings as their variables give them, before they are checked.
#[derive(Debug, Default)]
struct Settings {
    console_url: Option<String>,
    oidc_issuer: Option<String>,
    oidc_client_id: Option<String>,
    /// Comma-separated, as written.
    allowed_domains: Option<String>,
    /// Comma-separated, as written.
    allowed_groups: Option<String>,
    groups_claim: Option<String>,
    session_idle_hours: Option<u64>,
    session_absolute_hours: Option<u64>,
}

/// Maximum lifetime for stateless console sessions (72 hours), since cookies cannot be revoked
/// before expiry without server-side session storage.
const MAX_SESSION_HOURS: u64 = 72;

impl Settings {
    fn read() -> Result<Settings, Error> {
        let text = |variable| env::text(variable).map_err(Error::Refused);
        let hours = |variable| {
            env::parsed(variable, "a whole number of hours from 1 to 72", |text| {
                text.parse().ok().filter(|hours| (1..=MAX_SESSION_HOURS).contains(hours))
            })
            .map_err(Error::Refused)
        };
        Ok(Settings {
            console_url: text(env::CONSOLE_URL)?,
            oidc_issuer: text(env::OIDC_ISSUER)?,
            oidc_client_id: text(env::OIDC_CLIENT_ID)?,
            allowed_domains: text(env::ALLOWED_DOMAINS)?,
            allowed_groups: text(env::ALLOWED_GROUPS)?,
            groups_claim: text(env::GROUPS_CLAIM)?,
            session_idle_hours: hours(env::SESSION_IDLE_HOURS)?,
            session_absolute_hours: hours(env::SESSION_ABSOLUTE_HOURS)?,
        })
    }
}

/// The console's settings, read and checked. `Debug` shows neither secret.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    /// The address people reach the console at, without a trailing `/`; sign-in redirects back
    /// to it.
    pub(crate) public_url: String,
    pub(crate) sign_in: SignIn,
    pub(crate) client_secret: ClientSecret,
    /// The key the console's cookies are encrypted with.
    pub(crate) cookie_key: cookie::Key,
    pub(crate) session_idle: Duration,
    pub(crate) session_absolute: Duration,
    /// Whether the public URL is plain `http` on this machine, where browsers would not keep a
    /// `Secure` cookie everywhere, so the session cookie goes without `Secure` and its `__Host-`
    /// prefix.
    pub(crate) loopback_http: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SignIn {
    /// The identity provider's issuer URL; its configuration is discovered from there.
    pub(crate) issuer: String,
    /// Whether the issuer URL is plain `http` on this machine, so the provider HTTP client allows
    /// plain HTTP instead of requiring HTTPS.
    pub(crate) issuer_loopback_http: bool,
    pub(crate) client_id: String,
    /// People with an email in these domains may sign in.
    pub(crate) allowed_domains: Vec<String>,
    /// People in these provider groups may sign in.
    pub(crate) allowed_groups: Vec<String>,
    /// The claim of the identity token that lists a person's groups.
    pub(crate) groups_claim: String,
}

/// The bytes of a cookie key.
const COOKIE_KEY_BYTES: usize = 64;

impl Config {
    /// The console's origin (`scheme://host[:port]`) for `Origin` header checks on POST requests.
    pub(crate) fn public_origin(&self) -> String {
        url::Url::parse(&self.public_url)
            .map_or_else(|_| self.public_url.clone(), |parsed| parsed.origin().ascii_serialization())
    }

    /// The console's settings from the environment, or `None` when `DOWNBEAT_CONSOLE_URL` is not
    /// set and the console is off. A console setting given without it is refused.
    pub(crate) fn from_env() -> Result<Option<Config>, Error> {
        let client_secret = secret(env::OIDC_CLIENT_SECRET)?;
        let cookie_key = secret(env::COOKIE_KEY)?;
        Config::check(Settings::read()?, client_secret, cookie_key)
    }

    fn check(
        args: Settings,
        client_secret: Option<String>,
        cookie_key: Option<String>,
    ) -> Result<Option<Config>, Error> {
        let Some(url) = args.console_url else {
            let given: Vec<&str> = [
                (env::OIDC_ISSUER, args.oidc_issuer.is_some()),
                (env::OIDC_CLIENT_ID, args.oidc_client_id.is_some()),
                (env::OIDC_CLIENT_SECRET, client_secret.is_some()),
                (env::ALLOWED_DOMAINS, args.allowed_domains.is_some()),
                (env::ALLOWED_GROUPS, args.allowed_groups.is_some()),
                (env::GROUPS_CLAIM, args.groups_claim.is_some()),
                (env::SESSION_IDLE_HOURS, args.session_idle_hours.is_some()),
                (env::SESSION_ABSOLUTE_HOURS, args.session_absolute_hours.is_some()),
                (env::COOKIE_KEY, cookie_key.is_some()),
            ]
            .into_iter()
            .filter_map(|(variable, given)| given.then_some(variable))
            .collect();
            if given.is_empty() {
                return Ok(None);
            }
            return Err(Error::Refused(format!(
                "{} set without {}, which turns the console on; set it too, or remove them",
                given.join(", "),
                env::CONSOLE_URL
            )));
        };
        let loopback_http = check_https_or_loopback_http(
            &url,
            env::CONSOLE_URL,
            "the session cookie is only sent over an encrypted connection",
        )?;
        let (allowed_domains, allowed_groups) =
            (listed(args.allowed_domains.as_deref()), listed(args.allowed_groups.as_deref()));
        if allowed_domains.is_empty() && allowed_groups.is_empty() {
            return Err(Error::Refused(format!(
                "the console needs {} or {}: otherwise anyone the provider knows could sign in",
                env::ALLOWED_DOMAINS,
                env::ALLOWED_GROUPS
            )));
        }
        let needed = |value: Option<String>, variable: &str, what: &str| {
            value.ok_or_else(|| Error::Refused(format!("the console needs {variable}, {what}")))
        };
        let issuer = needed(args.oidc_issuer, env::OIDC_ISSUER, "the identity provider's issuer URL")?;
        let issuer_loopback_http = check_https_or_loopback_http(
            &issuer,
            env::OIDC_ISSUER,
            "sign-in tokens and provider metadata must travel over an encrypted connection",
        )?;
        let client_id = needed(args.oidc_client_id, env::OIDC_CLIENT_ID, "its client ID at the identity provider")?;
        let not_set =
            |variable: &str| Error::Secret { variable: variable.to_owned(), problem: "is not set".to_owned() };
        let client_secret = ClientSecret::new(client_secret.ok_or_else(|| not_set(env::OIDC_CLIENT_SECRET))?);
        let cookie_key = parse_cookie_key(&cookie_key.ok_or_else(|| not_set(env::COOKIE_KEY))?)?;
        let idle_hours = args.session_idle_hours.unwrap_or(1);
        Ok(Some(Config {
            public_url: url.trim_end_matches('/').to_owned(),
            sign_in: SignIn {
                issuer,
                issuer_loopback_http,
                client_id,
                allowed_domains,
                allowed_groups,
                groups_claim: args.groups_claim.unwrap_or_else(|| "groups".to_owned()),
            },
            client_secret,
            cookie_key,
            session_idle: Duration::from_hours(idle_hours),
            session_absolute: Duration::from_hours(args.session_absolute_hours.unwrap_or(idle_hours.max(3))),
            loopback_http,
        }))
    }
}

/// Checks that `raw` is a URL with no query, fragment, or credentials, and uses `https://` unless
/// its host is loopback (`localhost`, `127.0.0.1`, `[::1]`). Returns `true` for loopback plain HTTP.
fn check_https_or_loopback_http(raw: &str, variable: &str, https_reason: &str) -> Result<bool, Error> {
    let parsed =
        url::Url::parse(raw).map_err(|error| Error::Refused(format!("{variable} {raw} is not a URL: {error}")))?;
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(Error::Refused(format!("{variable} must not carry a query, fragment or credentials")));
    }
    let loopback = match parsed.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let loopback_http = parsed.scheme() == "http" && loopback;
    if parsed.scheme() != "https" && !loopback_http {
        return Err(Error::Refused(format!("{variable} must be https: {https_reason}")));
    }
    Ok(loopback_http)
}

/// The items of a comma-separated list, trimmed, without empty ones.
fn listed(items: Option<&str>) -> Vec<String> {
    items
        .iter()
        .flat_map(|items| items.split(','))
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect()
}

/// The cookie key from its base64 text. No refusal shows the text.
fn parse_cookie_key(text: &str) -> Result<cookie::Key, Error> {
    let variable = env::COOKIE_KEY.to_owned();
    let text: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    // The decoder's own error names the offending byte, which is part of the secret.
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| Error::Secret { variable: variable.clone(), problem: format!("is not base64; {KEY_HINT}") })?;
    if bytes.len() != COOKIE_KEY_BYTES {
        return Err(Error::Secret {
            variable,
            problem: format!("must hold {COOKIE_KEY_BYTES} random bytes in base64, not {}; {KEY_HINT}", bytes.len()),
        });
    }
    Ok(cookie::Key::from(&bytes))
}

/// How to make a cookie key, for the refusals above.
const KEY_HINT: &str = "`openssl rand -base64 64` prints a key";

/// A secret from the environment, or `None` when it is not set. The error never carries the value:
/// `VarError`'s own text quotes a value that is not UTF-8.
fn secret(variable: &str) -> Result<Option<String>, Error> {
    std::env::var_os(variable)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| Error::Secret { variable: variable.to_owned(), problem: "is not valid UTF-8".to_owned() })
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use base64::Engine;

    use super::{Config, Settings};

    /// The console's settings with this URL, issuer, allowed domains and groups, and both secrets.
    fn read_with_issuer(url: &str, issuer: &str, domains: &[&str], groups: &[&str]) -> Result<Config, super::Error> {
        checked(settings(url, issuer, domains, groups))
    }

    fn settings(url: &str, issuer: &str, domains: &[&str], groups: &[&str]) -> Settings {
        let list = |items: &[&str]| (!items.is_empty()).then(|| items.join(","));
        Settings {
            console_url: Some(url.to_owned()),
            oidc_issuer: Some(issuer.to_owned()),
            oidc_client_id: Some("console".to_owned()),
            allowed_domains: list(domains),
            allowed_groups: list(groups),
            groups_claim: None,
            session_idle_hours: None,
            session_absolute_hours: None,
        }
    }

    fn checked(args: Settings) -> Result<Config, super::Error> {
        let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
        Config::check(args, Some("secret".to_owned()), Some(key)).map(Option::unwrap)
    }

    /// The console's settings with this URL and these allowed domains and groups, and both secrets.
    fn read(url: &str, domains: &[&str], groups: &[&str]) -> Result<Config, super::Error> {
        read_with_issuer(url, "https://id.example.com", domains, groups)
    }

    const BY_DOMAIN: &[&str] = &["example.com"];

    #[test]
    fn public_url_must_be_https_or_http_on_a_loopback_host() {
        for accepted in
            ["https://console.example.com", "http://localhost:7401", "http://127.0.0.1:7401", "http://[::1]:7401"]
        {
            assert!(read(accepted, BY_DOMAIN, &[]).is_ok(), "{accepted} is refused");
        }
        assert!(!read("https://console.example.com/", BY_DOMAIN, &[]).unwrap().loopback_http);
        let local = read("http://127.0.0.1:7401/", BY_DOMAIN, &[]).unwrap();
        assert!(local.loopback_http);
        assert_eq!(local.public_url, "http://127.0.0.1:7401", "the trailing slash is dropped");
        for refused in ["http://console.example.com", "http://10.0.0.5:7401", "ftp://console.example.com"] {
            let error = read(refused, BY_DOMAIN, &[]).expect_err(refused).to_string();
            assert!(error.contains("DOWNBEAT_CONSOLE_URL must be https"), "{refused}: {error}");
        }
    }

    #[test]
    fn a_longer_idle_limit_alone_lengthens_the_session() {
        let limits = |idle, absolute| {
            let args = settings("https://console.example.com", "https://id.example.com", BY_DOMAIN, &[]);
            let args = Settings { session_idle_hours: idle, session_absolute_hours: absolute, ..args };
            let config = checked(args).unwrap();
            [config.session_idle, config.session_absolute].map(|limit| limit.as_secs() / 3600)
        };
        assert_eq!(limits(None, None), [1, 3]);
        assert_eq!(limits(Some(2), None), [2, 3]);
        assert_eq!(limits(Some(8), None), [8, 8]);
        assert_eq!(limits(Some(8), Some(4)), [8, 4], "a limit that is set stands");
        assert_eq!(limits(None, Some(12)), [1, 12]);
    }

    #[test]
    fn someone_must_be_allowed_to_sign_in() {
        let error = read("https://console.example.com", &[], &[]).unwrap_err().to_string();
        assert!(error.contains("needs DOWNBEAT_ALLOWED_DOMAINS or DOWNBEAT_ALLOWED_GROUPS"), "{error}");
        let error = read("https://console.example.com", &[" ", ""], &[]).unwrap_err().to_string();
        assert!(error.contains("needs DOWNBEAT_ALLOWED_DOMAINS"), "empty items allow no one: {error}");
        let config = read("https://console.example.com", &[], &[" ops ", ""]).unwrap();
        assert_eq!(config.sign_in.allowed_groups, ["ops"]);
    }

    #[test]
    fn oidc_issuer_must_be_https_or_http_on_a_loopback_host() {
        let console = "https://console.example.com";
        for accepted in [
            "https://id.example.com",
            "https://id.example.com/realms/main",
            "http://localhost:8080",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
        ] {
            assert!(read_with_issuer(console, accepted, BY_DOMAIN, &[]).is_ok(), "{accepted} is refused");
        }
        assert!(
            !read_with_issuer(console, "https://id.example.com", BY_DOMAIN, &[]).unwrap().sign_in.issuer_loopback_http
        );
        assert!(
            read_with_issuer(console, "http://127.0.0.1:8080", BY_DOMAIN, &[]).unwrap().sign_in.issuer_loopback_http
        );
        for refused in ["http://id.example.com", "http://10.0.0.5:8080", "ftp://id.example.com"] {
            let error = read_with_issuer(console, refused, BY_DOMAIN, &[]).expect_err(refused).to_string();
            assert!(error.contains("DOWNBEAT_OIDC_ISSUER must be https"), "{refused}: {error}");
        }
        for bad_parts in [
            "https://id.example.com?a=1",
            "https://id.example.com#frag",
            "https://user@id.example.com",
            "https://user:pass@id.example.com",
        ] {
            let error = read_with_issuer(console, bad_parts, BY_DOMAIN, &[]).expect_err(bad_parts).to_string();
            assert!(
                error.contains("DOWNBEAT_OIDC_ISSUER must not carry a query, fragment or credentials"),
                "{bad_parts}: {error}"
            );
        }
        let error = read_with_issuer(console, "not a url", BY_DOMAIN, &[]).expect_err("not a url").to_string();
        assert!(error.contains("DOWNBEAT_OIDC_ISSUER not a url is not a URL"), "{error}");
    }
}
