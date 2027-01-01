//! The console's settings, from `DOWNBEAT_CONSOLE_URL` and the variables beside it: where people
//! reach the console, how they sign in (`DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`,
//! `DOWNBEAT_ALLOWED_GROUPS`, `DOWNBEAT_GROUPS_CLAIM` with top-level keys or RFC 6901 JSON
//! Pointers, and `DOWNBEAT_OIDC_SCOPES`), and how long a session lasts. The two secrets, the client
//! secret and the cookie key, are never shown. When no role authority (`DOWNBEAT_ROLE_*` or
//! `Definition::access_for`) is active, whoever sign-in admits may do everything in the console.

use std::time::Duration;

use base64::Engine;
use openidconnect::ClientSecret;

use super::Error;
use super::admission::Allowlist;
use crate::env;

#[cfg(test)]
mod tests;

/// The console's settings as their variables give them, before they are checked.
#[derive(Debug, Default)]
struct Settings {
    console_url: Option<String>,
    oidc_issuer: Option<String>,
    oidc_client_id: Option<String>,
    /// Comma- or space-separated extra OIDC scopes, as written.
    oidc_scopes: Option<String>,
    /// Comma-separated, as written.
    allowed_domains: Option<String>,
    /// Comma- or newline-separated, as written.
    allowed_emails: Option<String>,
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
        let present = |variable| env::present_text(variable).map_err(Error::Refused);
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
            oidc_scopes: text(env::OIDC_SCOPES)?,
            allowed_domains: present(env::ALLOWED_DOMAINS)?,
            allowed_emails: present(env::ALLOWED_EMAILS)?,
            allowed_groups: present(env::ALLOWED_GROUPS)?,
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
    /// Extra OIDC scopes requested alongside `email` and `profile`.
    pub(crate) oidc_scopes: Vec<String>,
    /// Outer sign-in allowlist (`DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`,
    /// `DOWNBEAT_ALLOWED_GROUPS`).
    pub(crate) allowlist: Allowlist,
    /// The claim of the identity token that lists a person's groups.
    pub(crate) groups_claim: String,
    /// Whether `DOWNBEAT_GROUPS_CLAIM` was explicitly set in the environment.
    pub(crate) groups_claim_explicit: bool,
}

impl SignIn {
    /// Whether OIDC groups can reach an active authority (explicit claim or configured group allowlist).
    pub(crate) fn passes_groups(&self) -> bool {
        self.groups_claim_explicit || !self.allowlist.groups().is_empty()
    }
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
    ///
    /// When `has_external_admission` is true (e.g. `DOWNBEAT_ROLE_*` lists console people), the
    /// `DOWNBEAT_ALLOWED_*` allowlist variables are optional.
    pub(crate) fn from_env(has_external_admission: bool) -> Result<Option<Config>, Error> {
        let client_secret = secret(env::OIDC_CLIENT_SECRET)?;
        let cookie_key = secret(env::COOKIE_KEY)?;
        Config::check(Settings::read()?, client_secret, cookie_key, has_external_admission)
    }

    fn check(
        args: Settings,
        client_secret: Option<String>,
        cookie_key: Option<String>,
        has_external_admission: bool,
    ) -> Result<Option<Config>, Error> {
        let Some(url) = args.console_url else {
            let given: Vec<&str> = [
                (env::OIDC_ISSUER, args.oidc_issuer.is_some()),
                (env::OIDC_CLIENT_ID, args.oidc_client_id.is_some()),
                (env::OIDC_CLIENT_SECRET, client_secret.is_some()),
                (env::OIDC_SCOPES, args.oidc_scopes.is_some()),
                (env::ALLOWED_DOMAINS, args.allowed_domains.is_some()),
                (env::ALLOWED_EMAILS, args.allowed_emails.is_some()),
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
        let allowlist = Allowlist::parse(
            args.allowed_domains.as_deref(),
            args.allowed_emails.as_deref(),
            args.allowed_groups.as_deref(),
        )?;
        if !has_external_admission && allowlist.is_empty() {
            return Err(Error::Refused(format!(
                "the console needs {}, {} or {}: otherwise anyone the provider knows could sign in",
                env::ALLOWED_DOMAINS,
                env::ALLOWED_EMAILS,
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
        let oidc_scopes = parse_oidc_scopes(args.oidc_scopes.as_deref())?;
        let groups_claim_explicit = args.groups_claim.is_some();
        let groups_claim = args.groups_claim.unwrap_or_else(|| "groups".to_owned());
        super::oidc::validate_groups_claim(&groups_claim)
            .map_err(|problem| Error::Refused(format!("{} {problem}", env::GROUPS_CLAIM)))?;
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
                oidc_scopes,
                allowlist,
                groups_claim,
                groups_claim_explicit,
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

/// Parses and validates `DOWNBEAT_OIDC_SCOPES` (comma- or ASCII-whitespace-separated). Each token
/// must match RFC 6749 §3.3 (`scope-token`); duplicates and the always-requested `openid`, `email`,
/// and `profile` scopes are omitted while preserving order.
fn parse_oidc_scopes(raw: Option<&str>) -> Result<Vec<String>, Error> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut scopes = Vec::new();
    for (index, scope) in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|s| !s.is_empty()).enumerate()
    {
        if !is_valid_oidc_scope(scope) {
            return Err(Error::Refused(format!("{} item {} is not a valid OIDC scope", env::OIDC_SCOPES, index + 1)));
        }
        if matches!(scope, "openid" | "email" | "profile") || scopes.iter().any(|seen| seen == scope) {
            continue;
        }
        scopes.push(scope.to_owned());
    }
    Ok(scopes)
}

/// RFC 6749 §3.3 `scope-token`: printable ASCII excluding space (`0x20`), `"` (`0x22`), and `\` (`0x5C`).
fn is_valid_oidc_scope(scope: &str) -> bool {
    !scope.is_empty() && scope.bytes().all(|byte| matches!(byte, 0x21 | 0x23..=0x5B | 0x5D..=0x7E))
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
