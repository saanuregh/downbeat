use super::*;
use crate::console::admission::Allowlist;

#[test]
fn same_origin_post_checks_sec_fetch_site_and_origin() {
    let mut headers = HeaderMap::new();
    assert!(same_origin_post(&headers, Some("https://console.example.com")), "clients without fetch metadata pass");

    headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("same-origin"));
    headers.insert(header::ORIGIN, HeaderValue::from_static("https://console.example.com"));
    assert!(same_origin_post(&headers, Some("https://console.example.com")));

    headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("cross-site"));
    assert!(!same_origin_post(&headers, Some("https://console.example.com")));

    headers.insert(SEC_FETCH_SITE, HeaderValue::from_static("same-site"));
    assert!(!same_origin_post(&headers, Some("https://console.example.com")));

    headers.remove(&SEC_FETCH_SITE);
    headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
    assert!(!same_origin_post(&headers, Some("https://console.example.com")));

    headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
    assert!(!same_origin_post(&headers, Some("https://console.example.com")));
}

fn test_config(domains: &[&str], emails: &[&str], groups: &[&str]) -> Config {
    use std::sync::OnceLock;
    use std::time::Duration;

    use openidconnect::ClientSecret;

    use crate::console::config::SignIn;

    static TEST_KEY: OnceLock<cookie::Key> = OnceLock::new();
    let cookie_key = TEST_KEY.get_or_init(cookie::Key::generate).clone();

    Config {
        public_url: "http://127.0.0.1:7401".to_owned(),
        sign_in: SignIn {
            issuer: "http://127.0.0.1:8080".to_owned(),
            issuer_loopback_http: true,
            client_id: "console".to_owned(),
            oidc_scopes: Vec::new(),
            allowlist: Allowlist::from_parts(domains, emails, groups),
            groups_claim: "groups".to_owned(),
            groups_claim_explicit: false,
        },
        client_secret: ClientSecret::new("secret".to_owned()),
        cookie_key,
        session_idle: Duration::from_hours(1),
        session_absolute: Duration::from_hours(3),
        loopback_http: true,
    }
}

fn cookie_headers(set_cookie: &HeaderValue) -> HeaderMap {
    let pair = set_cookie.to_str().unwrap().split(';').next().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, HeaderValue::from_str(pair).unwrap());
    headers
}

#[test]
fn send_header_enforces_the_3800_byte_cap_and_omits_empty_optional_fields() {
    let config = test_config(&["example.com"], &[], &[]);
    let started = now();
    let small = SessionCookie {
        email: "asha@example.com".to_owned(),
        csrf_token: "token".to_owned(),
        issued_at: started,
        last_used_at: started,
        subject: None,
        groups: Vec::new(),
    };
    let json = serde_json::to_value(&small).unwrap();
    let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["csrf_token", "email", "issued_at", "last_used_at"]);
    assert!(send_header(&config, &small).is_ok());

    let huge = SessionCookie {
        subject: Some("sub-1".to_owned()),
        groups: (0..80).map(|i| format!("very-long-identity-provider-group-name-{i:03}-padding")).collect(),
        ..small
    };
    let err = send_header(&config, &huge).unwrap_err();
    assert!(err.contains("3,800-byte limit"), "{err}");
    assert!(err.contains("DOWNBEAT_GROUPS_CLAIM"), "{err}");
}

#[tokio::test]
async fn current_session_rejects_revoked_email_or_domain() {
    let before = test_config(&[], &["asha@example.com", "ben@example.com"], &[]);
    let started = now();
    let ben_cookie = send_header(
        &before,
        &SessionCookie {
            email: "ben@example.com".to_owned(),
            csrf_token: "token".to_owned(),
            issued_at: started,
            last_used_at: started,
            subject: None,
            groups: Vec::new(),
        },
    )
    .unwrap();
    let headers = cookie_headers(&ben_cookie);

    assert!(
        matches!(current_session(&headers, &before, &Authority::Unrestricted, false).await, ActiveSession::Valid(..)),
        "allowed before narrowing"
    );

    let narrowed_emails = test_config(&[], &["asha@example.com"], &[]);
    assert!(
        matches!(
            current_session(&headers, &narrowed_emails, &Authority::Unrestricted, false).await,
            ActiveSession::Rejected { clear: true }
        ),
        "revoked when removed from emails"
    );

    let narrowed_domains = test_config(&["other.org"], &[], &[]);
    assert!(
        matches!(
            current_session(&headers, &narrowed_domains, &Authority::Unrestricted, false).await,
            ActiveSession::Rejected { clear: true }
        ),
        "revoked when domain removed"
    );
}

#[tokio::test]
async fn legacy_four_field_cookie_upgrades_cleanly_under_tier_1_group_rules() {
    use crate::access::env_roles::EnvRoles;

    let config = test_config(&[], &[], &[]);
    let started = now();
    let legacy_json = serde_json::json!({
        "email": "asha@example.com",
        "csrf_token": "token",
        "issued_at": started,
        "last_used_at": started,
    });
    let legacy_header = seal_header(&config, SESSION, &legacy_json, 3600);
    let headers = cookie_headers(&legacy_header);

    // Under Tier 1 with a group: role, the 0.9 cookie lacks `groups` -> Rejected { clear: true }.
    let group_roles = EnvRoles::parse(Some("group:viewers"), None).unwrap().unwrap();
    assert!(matches!(
        current_session(&headers, &config, &Authority::Env(group_roles), false).await,
        ActiveSession::Rejected { clear: true }
    ));

    // Under Tier 1 with ALLOWED_GROUPS + email role, missing `groups` also clears cleanly.
    let config_with_allowed_groups = test_config(&[], &[], &["ops"]);
    let email_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
    assert!(matches!(
        current_session(&headers, &config_with_allowed_groups, &Authority::Env(email_roles), false).await,
        ActiveSession::Rejected { clear: true }
    ));
}

#[tokio::test]
async fn custom_authority_clears_session_cookie_missing_subject_and_surfaces_unavailable() {
    let config = test_config(&[], &[], &[]);
    let started = now();
    let no_subject = send_header(
        &config,
        &SessionCookie {
            email: "asha@example.com".to_owned(),
            csrf_token: "token".to_owned(),
            issued_at: started,
            last_used_at: started,
            subject: None,
            groups: Vec::new(),
        },
    )
    .unwrap();
    let custom = Authority::custom(
        Arc::new(|_| Box::pin(async { Ok(Access::operator()) })),
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    );
    assert!(matches!(
        current_session(&cookie_headers(&no_subject), &config, &custom, false).await,
        ActiveSession::Rejected { clear: true }
    ));

    let with_subject = send_header(
        &config,
        &SessionCookie {
            email: "asha@example.com".to_owned(),
            csrf_token: "token".to_owned(),
            issued_at: started,
            last_used_at: started,
            subject: Some("sub-1".to_owned()),
            groups: Vec::new(),
        },
    )
    .unwrap();
    let with_subject_headers = cookie_headers(&with_subject);
    assert!(matches!(current_session(&with_subject_headers, &config, &custom, false).await, ActiveSession::Valid(..)));

    let unavailable = Authority::custom(
        Arc::new(|_| Box::pin(async { Err("hook unreachable".to_owned()) })),
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    );
    assert!(matches!(
        current_session(&with_subject_headers, &config, &unavailable, false).await,
        ActiveSession::Unavailable(detail) if detail == "hook unreachable"
    ));
}

#[tokio::test]
async fn current_session_retains_cookie_groups_on_session() {
    let config = test_config(&[], &[], &[]);
    let started = now();
    let cookie = send_header(
        &config,
        &SessionCookie {
            email: "lead@example.com".to_owned(),
            csrf_token: "token".to_owned(),
            issued_at: started,
            last_used_at: started,
            subject: Some("sub-lead".to_owned()),
            groups: vec!["admins".to_owned(), "sre-oncall".to_owned()],
        },
    )
    .unwrap();
    let headers = cookie_headers(&cookie);
    let ActiveSession::Valid(session, _) = current_session(&headers, &config, &Authority::Unrestricted, false).await
    else {
        panic!("expected valid session");
    };
    assert_eq!(session.groups(), &["admins", "sre-oncall"]);
}
