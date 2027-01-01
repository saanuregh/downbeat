use super::*;

#[test]
fn the_return_address_stays_on_this_console() {
    assert_eq!(safe_return(Some("/runs?status=failed")), "/runs?status=failed");
    assert_eq!(safe_return(Some("/authors")), "/authors");
    assert_eq!(safe_return(Some("https://evil.example")), "/");
    assert_eq!(safe_return(Some("//evil.example")), "/");
    assert_eq!(safe_return(Some("/\t/evil.example")), "/");
    assert_eq!(safe_return(Some("/\n/evil.example")), "/");
    assert_eq!(safe_return(Some("/\\evil.example")), "/");
    assert_eq!(safe_return(Some("/runs/café")), "/", "non-ASCII bytes stay out of Location");
    assert_eq!(safe_return(Some("/runs with space")), "/");
    assert_eq!(safe_return(Some("/auth/start")), "/", "no auth redirect loop");
    assert_eq!(safe_return(Some("/auth/sign-in?return=/")), "/");
    assert_eq!(safe_return(Some("/auth")), "/");
    assert_eq!(safe_return(None), "/");
    let long = format!("/runs?input={}", "x".repeat(MAX_RETURN_PATH));
    assert_eq!(safe_return(Some(&long)), "/", "a return path longer than the cap");
}

#[test]
fn configured_domain_email_and_group_restrictions_apply() {
    let with = |domains: &[&str], emails: &[&str], groups: &[&str]| SignIn {
        issuer: "https://id.example.com".to_owned(),
        issuer_loopback_http: false,
        client_id: "console".to_owned(),
        oidc_scopes: Vec::new(),
        allowed_domains: domains.iter().map(|s| (*s).to_owned()).collect(),
        allowed_emails: emails.iter().map(|s| (*s).to_owned()).collect(),
        allowed_groups: groups.iter().map(|s| (*s).to_owned()).collect(),
        groups_claim: "groups".to_owned(),
        groups_claim_explicit: false,
    };
    let domain_only = with(&["Example.com"], &[], &[]);
    assert!(may_sign_in(&domain_only, "asha@example.COM", &[]));
    assert!(!may_sign_in(&domain_only, "mallory@elsewhere.org", &[]));

    let email_only = with(&[], &["Asha@Gmail.com"], &[]);
    assert!(may_sign_in(&email_only, "asha@gmail.COM", &[]));
    assert!(!may_sign_in(&email_only, "other@gmail.com", &[]));

    let domain_or_email = with(&["example.com"], &["contractor@elsewhere.org"], &[]);
    assert!(may_sign_in(&domain_or_email, "asha@example.com", &[]));
    assert!(may_sign_in(&domain_or_email, "CONTRACTOR@elsewhere.org", &[]));
    assert!(!may_sign_in(&domain_or_email, "other@elsewhere.org", &[]));

    let group_only = with(&[], &[], &["operators"]);
    let ops = allowed_groups(&group_only, vec!["operators".to_owned(), "everyone".to_owned()]);
    assert_eq!(ops, ["operators"], "only the groups the console lists are kept");
    assert!(may_sign_in(&group_only, "contractor@elsewhere.org", &ops));
    assert!(!may_sign_in(&group_only, "contractor@elsewhere.org", &[]));

    let both = with(&["Example.com"], &["contractor@elsewhere.org"], &["operators"]);
    assert!(may_sign_in(&both, "asha@example.COM", &ops));
    assert!(may_sign_in(&both, "contractor@elsewhere.org", &ops));
    assert!(!may_sign_in(&both, "asha@example.COM", &[]), "domain alone is not enough when groups are set");
    assert!(!may_sign_in(&both, "contractor@elsewhere.org", &[]), "email alone is not enough when groups are set");
    assert!(
        !may_sign_in(&both, "other@elsewhere.org", &ops),
        "group alone is not enough when domains or emails are set"
    );
    assert!(!may_sign_in(&with(&[], &[], &[]), "asha@example.com", &ops), "empty config admits no one");
}

#[test]
fn sign_in_cookie_name_validation_rejects_arbitrary_names() {
    assert!(valid_sign_in_cookie("downbeat_sign_in_abcDEF0123_-"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_bad;value"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_bad space"));
    assert!(!valid_sign_in_cookie(&format!("downbeat_sign_in_{}", "a".repeat(MAX_STATE_LEN + 1))));
}

#[tokio::test]
async fn cookie_groups_filters_to_referenced_groups_under_tier_1_and_is_empty_when_unconfigured() {
    use crate::access::roles::EnvRoles;

    let sign_in = SignIn {
        issuer: "https://id.example.com".to_owned(),
        issuer_loopback_http: false,
        client_id: "console".to_owned(),
        oidc_scopes: Vec::new(),
        allowed_domains: Vec::new(),
        allowed_emails: Vec::new(),
        allowed_groups: vec!["corp".to_owned()],
        groups_claim: "groups".to_owned(),
        groups_claim_explicit: false,
    };
    let raw = vec![
        "noise".to_owned(),
        "ops".to_owned(),
        "corp".to_owned(),
        "viewers".to_owned(),
        "ops".to_owned(),
        "unrelated".to_owned(),
    ];

    assert!(
        cookie_groups_for(&sign_in, &Authority::Unrestricted, raw.clone()).await.unwrap().is_empty(),
        "unconfigured mode keeps empty groups even when ALLOWED_GROUPS is set"
    );

    let roles = EnvRoles::parse(Some("group:viewers"), Some("group:ops")).unwrap().unwrap();
    assert_eq!(
        cookie_groups_for(&sign_in, &Authority::Env(roles), raw).await.unwrap(),
        vec!["corp".to_owned(), "ops".to_owned(), "viewers".to_owned()],
        "sorted, deduplicated union of allowed_groups and referenced role groups"
    );
}

#[tokio::test]
async fn cookie_groups_for_custom_authority_respects_explicit_groups_claim_and_allowed_groups() {
    let custom = Authority::custom(
        Arc::new(|_| Box::pin(async { Ok(crate::access::Access::operator()) })),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let raw = vec!["zeta".to_owned(), "ops".to_owned(), "alpha".to_owned(), "ops".to_owned()];
    let make = |explicit: bool, allowed: &[&str]| SignIn {
        issuer: "https://id.example.com".to_owned(),
        issuer_loopback_http: false,
        client_id: "console".to_owned(),
        oidc_scopes: Vec::new(),
        allowed_domains: Vec::new(),
        allowed_emails: Vec::new(),
        allowed_groups: allowed.iter().map(|s| (*s).to_owned()).collect(),
        groups_claim: "groups".to_owned(),
        groups_claim_explicit: explicit,
    };

    assert_eq!(
        cookie_groups_for(&make(true, &[]), &custom, raw.clone()).await.unwrap(),
        vec!["alpha".to_owned(), "ops".to_owned(), "zeta".to_owned()],
        "explicit DOWNBEAT_GROUPS_CLAIM keeps all raw groups sorted & deduped"
    );
    assert_eq!(
        cookie_groups_for(&make(false, &["ops", "missing"]), &custom, raw.clone()).await.unwrap(),
        vec!["ops".to_owned()],
        "implicit groups claim with ALLOWED_GROUPS filters to allowed_groups"
    );
    assert!(
        cookie_groups_for(&make(false, &[]), &custom, raw).await.unwrap().is_empty(),
        "implicit groups claim without ALLOWED_GROUPS drops raw groups to avoid cookie overflow"
    );
}
