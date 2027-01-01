use base64::Engine;

use super::{Config, Settings};
use crate::console::admission::Allowlist;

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
        oidc_scopes: None,
        allowed_domains: list(domains),
        allowed_emails: None,
        allowed_groups: list(groups),
        groups_claim: None,
        session_idle_hours: None,
        session_absolute_hours: None,
    }
}

fn checked(args: Settings) -> Result<Config, super::Error> {
    checked_with_admission(args, false)
}

fn checked_with_admission(args: Settings, has_external_admission: bool) -> Result<Config, super::Error> {
    let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
    Config::check(args, Some("secret".to_owned()), Some(key), has_external_admission).map(Option::unwrap)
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
    assert!(
        error.contains("needs DOWNBEAT_ALLOWED_DOMAINS, DOWNBEAT_ALLOWED_EMAILS or DOWNBEAT_ALLOWED_GROUPS"),
        "{error}"
    );
    let error = read("https://console.example.com", &[" ", ""], &[]).unwrap_err().to_string();
    assert!(error.contains("DOWNBEAT_ALLOWED_DOMAINS is set but empty"), "empty items refused: {error}");
    let config = read("https://console.example.com", &[], &[" ops ", ""]).unwrap();
    assert_eq!(config.sign_in.allowlist.groups(), ["ops"]);

    // Present-but-empty ALLOWED_DOMAINS or ALLOWED_GROUPS fail closed even alongside external
    // admission or another allowlist, so a misrendered template cannot silently drop a gate.
    for empty in ["", "   ", ",", " , "] {
        let mut domain_args = settings("https://console.example.com", "https://id.example.com", &[], &["ops"]);
        domain_args.allowed_domains = Some(empty.to_owned());
        let domain_err = checked_with_admission(domain_args, true).unwrap_err().to_string();
        assert!(domain_err.contains("DOWNBEAT_ALLOWED_DOMAINS is set but empty"), "{empty:?}: {domain_err}");

        let mut group_args = settings("https://console.example.com", "https://id.example.com", &["example.com"], &[]);
        group_args.allowed_groups = Some(empty.to_owned());
        let group_err = checked_with_admission(group_args, true).unwrap_err().to_string();
        assert!(group_err.contains("DOWNBEAT_ALLOWED_GROUPS is set but empty"), "{empty:?}: {group_err}");
    }

    // External admission (e.g. DOWNBEAT_ROLE_* with person items) satisfies admission without ALLOWED_*.
    let args = settings("https://console.example.com", "https://id.example.com", &[], &[]);
    let external = checked_with_admission(args, true).unwrap();
    assert!(external.sign_in.allowlist.is_empty());
    assert!(!external.sign_in.groups_claim_explicit);
}

#[test]
fn allowed_emails_config_wiring_and_orphan_refusal() {
    let mut args = settings("https://console.example.com", "https://id.example.com", &[], &[]);
    args.allowed_emails = Some(" asha@example.com ,\n ben@other.org \n,".to_owned());
    let config = checked(args).unwrap();
    assert_eq!(config.sign_in.allowlist, Allowlist::from_parts(&[], &["asha@example.com", "ben@other.org"], &[]));

    let orphan = Config::check(
        Settings { allowed_emails: Some("asha@example.com".to_owned()), ..Settings::default() },
        None,
        None,
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(orphan.contains("DOWNBEAT_ALLOWED_EMAILS set without DOWNBEAT_CONSOLE_URL"), "{orphan}");
}

#[test]
fn oidc_scopes_parses_deduplicates_and_validates() {
    let with_scopes = |scopes: Option<&str>| {
        let mut args = settings("https://console.example.com", "https://id.example.com", BY_DOMAIN, &[]);
        args.oidc_scopes = scopes.map(str::to_owned);
        checked(args)
    };

    let config = with_scopes(Some("groups, openid offline_access groups email profile")).unwrap();
    assert_eq!(config.sign_in.oidc_scopes, ["groups", "offline_access"]);

    let empty = with_scopes(Some(" , \t ")).unwrap();
    assert!(empty.sign_in.oidc_scopes.is_empty());

    for bad in ["bad\"scope", "bad\\scope", "café", "bad\x07scope"] {
        let error = with_scopes(Some(&format!("groups {bad}"))).unwrap_err().to_string();
        assert!(error.contains("DOWNBEAT_OIDC_SCOPES item 2 is not a valid OIDC scope"), "{bad:?}: {error}");
    }

    let orphan =
        Config::check(Settings { oidc_scopes: Some("groups".to_owned()), ..Settings::default() }, None, None, false)
            .unwrap_err()
            .to_string();
    assert!(orphan.contains("DOWNBEAT_OIDC_SCOPES set without DOWNBEAT_CONSOLE_URL"), "{orphan}");
}

#[test]
fn groups_claim_validates_json_pointer_syntax() {
    let with_claim = |claim: &str| {
        let mut args = settings("https://console.example.com", "https://id.example.com", BY_DOMAIN, &[]);
        args.groups_claim = Some(claim.to_owned());
        checked(args)
    };

    let configured = with_claim("/realm_access/roles").unwrap();
    assert_eq!(configured.sign_in.groups_claim, "/realm_access/roles");
    assert!(configured.sign_in.groups_claim_explicit);
    for bad in ["/", "/bad~2escape", "/trailing~"] {
        let error = with_claim(bad).unwrap_err().to_string();
        assert!(error.contains("DOWNBEAT_GROUPS_CLAIM"), "{bad:?}: {error}");
    }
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
    assert!(!read_with_issuer(console, "https://id.example.com", BY_DOMAIN, &[]).unwrap().sign_in.issuer_loopback_http);
    assert!(read_with_issuer(console, "http://127.0.0.1:8080", BY_DOMAIN, &[]).unwrap().sign_in.issuer_loopback_http);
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
