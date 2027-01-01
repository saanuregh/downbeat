use std::collections::BTreeSet;
use std::sync::Arc;

use super::*;
use crate::access::env_roles::EnvRoles;

fn sign_in_with(allowlist: Allowlist, groups_claim_explicit: bool) -> SignIn {
    SignIn {
        issuer: "https://id.example.com".to_owned(),
        issuer_loopback_http: false,
        client_id: "console".to_owned(),
        oidc_scopes: Vec::new(),
        allowlist,
        groups_claim: "groups".to_owned(),
        groups_claim_explicit,
    }
}

fn vec_strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn allowlist_parse_validates_items_and_refuses_empty_or_overlap() {
    let empty = Allowlist::parse(None, None, None).unwrap();
    assert!(empty.is_empty());
    assert!(empty.groups().is_empty());

    let parsed = Allowlist::parse(
        Some(" example.com , , other.org "),
        Some(" asha@third.net ,\n ben@fourth.io \n,"),
        Some(" ops , , viewers "),
    )
    .unwrap();
    assert_eq!(
        parsed,
        Allowlist::from_parts(&["example.com", "other.org"], &["asha@third.net", "ben@fourth.io"], &["ops", "viewers"],)
    );
    assert!(!parsed.is_empty());
    assert_eq!(parsed.groups(), ["ops", "viewers"]);

    for raw in ["", "   ", ",", " , ", ",\n,"] {
        if !raw.contains('\n') {
            let domain_err = Allowlist::parse(Some(raw), None, Some("ops")).unwrap_err().to_string();
            assert!(domain_err.contains("DOWNBEAT_ALLOWED_DOMAINS is set but empty"), "{raw:?}: {domain_err}");

            let group_err = Allowlist::parse(Some("example.com"), None, Some(raw)).unwrap_err().to_string();
            assert!(group_err.contains("DOWNBEAT_ALLOWED_GROUPS is set but empty"), "{raw:?}: {group_err}");
        }

        let email_err = Allowlist::parse(None, Some(raw), None).unwrap_err().to_string();
        assert!(email_err.contains("DOWNBEAT_ALLOWED_EMAILS is set but empty"), "{raw:?}: {email_err}");
    }

    for bad in [
        "not-an-email",
        "a@b@c.com",
        "@example.com",
        "asha@",
        "asha @example.com",
        "asha\x07@example.com",
        "asha\u{00A0}@example.com",
    ] {
        let err = Allowlist::parse(None, Some(&format!("good@example.com, {bad}")), None).unwrap_err().to_string();
        assert!(err.contains("DOWNBEAT_ALLOWED_EMAILS item 2 is not a valid email address"), "{bad:?}: {err}");
        assert!(!err.contains(bad), "refusal must not echo raw text: {err}");
    }

    let overlap = Allowlist::parse(Some("Example.com"), Some("asha@EXAMPLE.com"), None).unwrap_err().to_string();
    assert!(overlap.contains("DOWNBEAT_ALLOWED_EMAILS") && overlap.contains("DOWNBEAT_ALLOWED_DOMAINS"), "{overlap}");
}

#[test]
fn allowlist_matching_applies_domain_email_and_group_rules() {
    let domain_only = Allowlist::from_parts(&["Example.com"], &[], &[]);
    let email_only = Allowlist::from_parts(&[], &["Asha@Gmail.com"], &[]);
    let domain_or_email = Allowlist::from_parts(&["example.com"], &["contractor@elsewhere.org"], &[]);
    let group_only = Allowlist::from_parts(&[], &[], &["operators"]);
    let both = Allowlist::from_parts(&["Example.com"], &["contractor@elsewhere.org"], &["operators"]);
    let empty = Allowlist::default();

    let cases: [(&str, &Allowlist, &str, &[&str], bool); 15] = [
        ("domain match (case-insensitive)", &domain_only, "asha@example.COM", &[], true),
        ("domain mismatch", &domain_only, "mallory@elsewhere.org", &[], false),
        ("email match (case-insensitive)", &email_only, "asha@gmail.COM", &[], true),
        ("email mismatch", &email_only, "other@gmail.com", &[], false),
        ("domain or email: domain hits", &domain_or_email, "asha@example.com", &[], true),
        ("domain or email: email hits", &domain_or_email, "CONTRACTOR@elsewhere.org", &[], true),
        ("domain or email: neither hits", &domain_or_email, "other@elsewhere.org", &[], false),
        ("group only: matching group", &group_only, "contractor@elsewhere.org", &["operators", "everyone"], true),
        ("group only: no matching group", &group_only, "contractor@elsewhere.org", &["everyone"], false),
        ("domain and group: both hit", &both, "asha@example.COM", &["operators"], true),
        ("email and group: both hit", &both, "contractor@elsewhere.org", &["operators"], true),
        ("domain alone rejected when groups are set", &both, "asha@example.COM", &[], false),
        ("email alone rejected when groups are set", &both, "contractor@elsewhere.org", &[], false),
        ("group alone rejected when domains or emails are set", &both, "other@elsewhere.org", &["operators"], false),
        ("empty allowlist admits no one", &empty, "asha@example.com", &["operators"], false),
    ];

    for (label, allowlist, email, user_groups, admitted) in cases {
        assert_eq!(allowlist.admits(email, &vec_strings(user_groups)), admitted, "{label}");
    }

    assert!(empty.allows_address("anyone@example.com"));
    assert!(empty.allows_domain("anything.test"));
    assert!(domain_only.allows_domain("EXAMPLE.COM"));
    assert!(!domain_only.allows_domain("elsewhere.org"));
    assert!(email_only.allows_domain("gmail.com"));
    assert!(!email_only.allows_domain("example.com"));
    assert!(group_only.allows_domain("elsewhere.org"));
    assert!(empty.allows_groups(&[]));
    assert_eq!(domain_only.refusal_reason(), "not in an allowed domain or group");
    assert_eq!(email_only.refusal_reason(), "not in an allowed email, domain or group");
}

#[tokio::test]
async fn admit_sign_in_handles_allowlist_unrestricted_env_and_custom_authorities() {
    // Unrestricted preserves the 4-field 0.9 cookie shape (no subject, no groups) even when
    // ALLOWED_GROUPS is configured.
    let unrestricted_cfg = sign_in_with(Allowlist::from_parts(&["example.com"], &[], &["ops"]), false);
    assert_eq!(
        admit_sign_in(
            &unrestricted_cfg,
            &Authority::Unrestricted,
            "asha@example.com",
            "sub-1",
            vec_strings(&["ops", "noise"]),
        )
        .await,
        Ok(AdmittedSignIn { subject: None, groups: Vec::new() })
    );
    assert_eq!(
        admit_sign_in(
            &unrestricted_cfg,
            &Authority::Unrestricted,
            "asha@example.com",
            "sub-1",
            vec_strings(&["other"]),
        )
        .await,
        Err(SignInDenial::Forbidden { reason: "not in an allowed domain or group" })
    );

    let email_cfg = sign_in_with(Allowlist::from_parts(&[], &["asha@example.com"], &[]), false);
    assert_eq!(
        admit_sign_in(&email_cfg, &Authority::Unrestricted, "mallory@example.com", "sub-2", Vec::new()).await,
        Err(SignInDenial::Forbidden { reason: "not in an allowed email, domain or group" })
    );

    // Env roles without outer allowlist: keeps subject and filtered role+allowed groups, refuses
    // people with no assigned role.
    let roles = EnvRoles::parse(Some("group:viewers"), Some("group:ops")).unwrap().unwrap();
    let env_auth = Authority::Env(roles);
    let open_outer = sign_in_with(Allowlist::default(), false);
    assert_eq!(
        admit_sign_in(&open_outer, &env_auth, "asha@example.com", "sub-1", vec_strings(&["noise", "ops", "ops"])).await,
        Ok(AdmittedSignIn { subject: Some("sub-1".to_owned()), groups: vec_strings(&["ops"]) })
    );
    assert_eq!(
        admit_sign_in(&open_outer, &env_auth, "asha@example.com", "sub-1", vec_strings(&["noise"])).await,
        Err(SignInDenial::Forbidden { reason: "not assigned a console role" })
    );

    // Custom authority: explicit groups_claim keeps all raw groups sorted/deduped; Access::none
    // refuses with "not assigned a console role"; hook error surfaces Unavailable.
    let custom_ok = Authority::custom(
        Arc::new(|who| {
            Box::pin(async move {
                if who.groups().iter().any(|group| group == "ops") {
                    Ok(Access::operator())
                } else {
                    Ok(Access::none())
                }
            })
        }),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let explicit_cfg = sign_in_with(Allowlist::default(), true);
    assert_eq!(
        admit_sign_in(&explicit_cfg, &custom_ok, "asha@example.com", "sub-9", vec_strings(&["zeta", "ops", "ops"]))
            .await,
        Ok(AdmittedSignIn { subject: Some("sub-9".to_owned()), groups: vec_strings(&["ops", "zeta"]) })
    );
    assert_eq!(
        admit_sign_in(&explicit_cfg, &custom_ok, "asha@example.com", "sub-9", vec_strings(&["other"])).await,
        Err(SignInDenial::Forbidden { reason: "not assigned a console role" })
    );

    let custom_err = Authority::custom(
        Arc::new(|_| Box::pin(async { Err("directory down".to_owned()) })),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    assert_eq!(
        admit_sign_in(&explicit_cfg, &custom_err, "asha@example.com", "sub-9", Vec::new()).await,
        Err(SignInDenial::Unavailable("directory down".to_owned()))
    );
}

#[tokio::test]
async fn authorize_session_preserves_unrestricted_four_field_cookie_and_enforces_authorities() {
    // Critical invariant: under Authority::Unrestricted, SessionCookie omits `groups`, so an
    // empty `groups` slice MUST still be authorized even when ALLOWED_GROUPS is set; address
    // allowlists are always enforced.
    let domain_and_group = sign_in_with(Allowlist::from_parts(&["example.com"], &[], &["ops"]), false);
    assert_eq!(
        authorize_session(&domain_and_group, &Authority::Unrestricted, "asha@example.com", None, &[]).await,
        SessionDecision::Allowed(Access::operator())
    );
    assert_eq!(
        authorize_session(&domain_and_group, &Authority::Unrestricted, "mallory@other.org", None, &[]).await,
        SessionDecision::Rejected
    );

    // Under Authority::Env, ALLOWED_GROUPS IS re-checked on every request and role membership is
    // evaluated live.
    let env_auth = Authority::Env(EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap());
    assert_eq!(
        authorize_session(&domain_and_group, &env_auth, "asha@example.com", Some("sub-1"), &[]).await,
        SessionDecision::Rejected,
        "missing allowed group rejected when authority enforces access"
    );
    assert_eq!(
        authorize_session(&domain_and_group, &env_auth, "asha@example.com", Some("sub-1"), &vec_strings(&["ops"]))
            .await,
        SessionDecision::Allowed(Access::viewer())
    );
    assert_eq!(
        authorize_session(&domain_and_group, &env_auth, "other@example.com", Some("sub-2"), &vec_strings(&["ops"]))
            .await,
        SessionDecision::Rejected,
        "unassigned user rejected even when outer allowlist passes"
    );

    // Under Authority::Custom, missing subject clears the session; present subject resolves
    // through the hook; transient hook failures return Unavailable so the caller answers 503
    // without clearing the cookie.
    let open = sign_in_with(Allowlist::default(), false);
    let custom_ok = Authority::custom(
        Arc::new(|who| {
            Box::pin(
                async move { if who.subject() == Some("sub-1") { Ok(Access::operator()) } else { Ok(Access::none()) } },
            )
        }),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    assert_eq!(
        authorize_session(&open, &custom_ok, "asha@example.com", None, &[]).await,
        SessionDecision::Rejected,
        "Authority::Custom rejects sessions missing subject"
    );
    assert_eq!(
        authorize_session(&open, &custom_ok, "asha@example.com", Some("sub-1"), &[]).await,
        SessionDecision::Allowed(Access::operator())
    );
    assert_eq!(
        authorize_session(&open, &custom_ok, "asha@example.com", Some("sub-other"), &[]).await,
        SessionDecision::Rejected
    );

    let custom_err = Authority::custom(
        Arc::new(|_| Box::pin(async { Err("hook timeout".to_owned()) })),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    assert_eq!(
        authorize_session(&open, &custom_err, "asha@example.com", Some("sub-1"), &[]).await,
        SessionDecision::Unavailable("hook timeout".to_owned())
    );
}
