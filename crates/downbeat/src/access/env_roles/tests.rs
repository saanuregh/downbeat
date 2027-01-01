use super::*;

fn ctx<'a>(client_names: &'a [&'a str]) -> RolesContext<'a> {
    RolesContext { has_listen: true, local_mode: false, has_custom_hook: false, has_console: true, client_names }
}

#[test]
fn none_when_both_variables_unset() {
    assert_eq!(EnvRoles::parse(None, None), Ok(None));
}

#[test]
fn fifteen_email_multiline_case_a() {
    let viewers = "\n\
        v1@example.com, V2@Example.com,\n\
        v3@example.com\n\
        v4@example.com, v5@example.com\n\
        v6@example.com\n\
        v7@example.com, v8@example.com\n\
        v9@example.com\n\
        v10@example.com\n";
    let operators = "\
        op1@example.com,\n\
        OP2@EXAMPLE.COM, op3@example.com\n\
        op4@example.com\n\
        op5@example.com\n";

    let roles = EnvRoles::parse(Some(viewers), Some(operators)).unwrap().unwrap();
    assert!(roles.has_person_rules());
    assert!(roles.referenced_groups().is_empty());
    assert_eq!(roles.validate(&ctx(&[])), Ok(()));

    assert_eq!(roles.access_for(&Who::person("v2@example.com", "s")), Access::viewer());
    assert_eq!(roles.access_for(&Who::person("V10@EXAMPLE.COM", "s")), Access::viewer());
    assert_eq!(roles.access_for(&Who::person("op2@example.com", "s")), Access::operator());
    assert_eq!(roles.access_for(&Who::person("unlisted@example.com", "s")), Access::none());
}

#[test]
fn email_domain_group_and_key_matching_and_union() {
    let roles = EnvRoles::parse(
        Some("domain:ExampleComp.com, key:reader"),
        Some("asha@examplecomp.com, group:ops#prod, key:deployer"),
    )
    .unwrap()
    .unwrap();

    assert_eq!(roles.validate(&ctx(&["reader", "deployer"])), Ok(()));
    assert_eq!(roles.referenced_groups(), BTreeSet::from(["ops#prod".to_owned()]));

    // Viewer domain only
    assert_eq!(roles.access_for(&Who::person("bob@examplecomp.com", "s")), Access::viewer());
    // Multi-match union: viewer domain + operator email -> operator
    assert_eq!(roles.access_for(&Who::person("ASHA@ExampleComp.com", "s")), Access::operator());
    // Multi-match union: viewer domain + operator group -> operator
    assert_eq!(
        roles.access_for(&Who::person("carol@examplecomp.com", "s").with_groups(["ops#prod"])),
        Access::operator()
    );
    // Group is case-sensitive
    assert_eq!(roles.access_for(&Who::person("carol@other.com", "s").with_groups(["OPS#PROD"])), Access::none());
    // API keys
    assert_eq!(roles.access_for(&Who::key("reader")), Access::viewer());
    assert_eq!(roles.access_for(&Who::key("deployer")), Access::operator());
    assert_eq!(roles.access_for(&Who::key("unknown")), Access::none());
}

#[test]
fn refuses_present_but_empty_values() {
    for empty in ["", "   ", ",\n,", " , \n "] {
        let err = EnvRoles::parse(Some(empty), None).unwrap_err();
        assert!(err.contains(env::ROLE_VIEWER), "{err}");
        assert!(err.contains("empty"), "{err}");

        let err = EnvRoles::parse(None, Some(empty)).unwrap_err();
        assert!(err.contains(env::ROLE_OPERATOR), "{err}");
        assert!(err.contains("empty"), "{err}");
    }
}

#[test]
fn refuses_malformed_items_without_echoing_raw_text() {
    let cases = [
        ("not-an-email", Some("not-an-email")),
        ("a@b@c.com", Some("a@b@c.com")),
        ("bad email@example.com", Some("bad email")),
        ("domain:", None),
        ("domain:a@b.com", Some("a@b.com")),
        ("domain:bad value", Some("bad value")),
        ("group:", None),
        ("group:   ", None),
        ("group:secret\x07group", Some("secret")),
        ("key:", None),
        ("key:secret\x07key", Some("secret")),
        ("user:secret-alice", Some("secret-alice")),
        ("email:secret@example.com", Some("secret@example.com")),
        ("EMAIL:secret@example.com", Some("secret@example.com")),
    ];

    for (raw, secret_fragment) in cases {
        let err = EnvRoles::parse(Some(raw), None).unwrap_err();
        assert!(err.contains(env::ROLE_VIEWER), "{raw}: {err}");
        assert!(err.contains("item 1"), "{raw}: {err}");
        if let Some(secret) = secret_fragment {
            assert!(!err.contains(secret), "raw text leaked for {raw}: {err}");
        }
    }

    let email_nudge = EnvRoles::parse(Some("email:secret@example.com"), None).unwrap_err();
    assert!(email_nudge.contains("without `email:`"), "{email_nudge}");
}

#[test]
fn refuses_duplicate_subjects_within_and_across_variables() {
    let within = EnvRoles::parse(Some("asha@example.com, ASHA@EXAMPLE.COM"), None).unwrap_err();
    assert!(within.contains(env::ROLE_VIEWER), "{within}");
    assert!(within.contains("item 2"), "{within}");
    assert!(!within.contains("asha@example.com"), "{within}");

    let domain_within = EnvRoles::parse(Some("domain:Example.com, domain:example.com"), None).unwrap_err();
    assert!(domain_within.contains("duplicates item 1"), "{domain_within}");
    assert!(!domain_within.contains("example.com"), "{domain_within}");

    let across = EnvRoles::parse(Some("asha@example.com"), Some("ASHA@example.com")).unwrap_err();
    assert!(across.contains(env::ROLE_OPERATOR), "{across}");
    assert!(across.contains(env::ROLE_VIEWER), "{across}");
    assert!(!across.contains("asha"), "{across}");

    // Viewer email whose domain is granted operator access is refused without echoing the email/domain.
    let narrowed = EnvRoles::parse(Some("intern@Example.com"), Some("domain:example.com")).unwrap_err();
    assert!(narrowed.contains(env::ROLE_VIEWER) && narrowed.contains("item 1"), "{narrowed}");
    assert!(narrowed.contains(env::ROLE_OPERATOR) && narrowed.contains("item 1"), "{narrowed}");
    assert!(!narrowed.contains("intern") && !narrowed.contains("example.com"), "{narrowed}");

    // The opposite direction (viewer domain + operator email promotion) stays valid.
    let promoted = EnvRoles::parse(Some("domain:example.com"), Some("alice@example.com")).unwrap().unwrap();
    assert_eq!(promoted.access_for(&Who::person("alice@example.com", "sub")), Access::operator());
    assert_eq!(promoted.access_for(&Who::person("bob@example.com", "sub")), Access::viewer());
}

#[test]
fn validation_refuses_invalid_server_combinations() {
    let person_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
    let key_only_roles = EnvRoles::parse(None, Some("key:ci")).unwrap().unwrap();

    let mut c = ctx(&[]);
    c.local_mode = true;
    assert!(person_roles.validate(&c).unwrap_err().contains(env::LOCAL));

    let mut c = ctx(&[]);
    c.has_custom_hook = true;
    assert!(person_roles.validate(&c).unwrap_err().contains("Definition::access_for"));

    let mut c = ctx(&[]);
    c.has_listen = false;
    assert!(person_roles.validate(&c).unwrap_err().contains(env::LISTEN));

    let mut c = ctx(&[]);
    c.has_console = false;
    assert!(person_roles.validate(&c).unwrap_err().contains(env::CONSOLE_URL));

    // Console enabled without any person rules (A1)
    let c = ctx(&["ci"]);
    assert!(key_only_roles.validate(&c).unwrap_err().contains(env::CONSOLE_URL));

    // Unknown key:<name> refuses by var + item index and never echoes the raw value.
    let unknown_caller_roles = EnvRoles::parse(None, Some("key:pasted-raw-value")).unwrap().unwrap();
    let mut c = ctx(&[]);
    c.has_console = false;
    let err = unknown_caller_roles.validate(&c).unwrap_err();
    assert!(err.contains(env::ROLE_OPERATOR) && err.contains("item 1"), "{err}");
    assert!(err.contains(env::API_KEYS), "{err}");
    assert!(!err.contains("pasted-raw-value"), "must not echo raw key value: {err}");

    // Leading whitespace after `group:` is trimmed so `"group: ops"` matches `"ops"`.
    let spaced_group = EnvRoles::parse(None, Some("group: ops")).unwrap().unwrap();
    assert_eq!(
        spaced_group.access_for(&Who::person("asha@example.com", "sub").with_groups(["ops"])),
        Access::operator()
    );

    // Unmapped API key in DOWNBEAT_API_KEYS (A1)
    let mut c = ctx(&["ci", "orphan"]);
    c.has_console = false;
    let err = key_only_roles.validate(&c).unwrap_err();
    assert!(err.contains("orphan"), "{err}");
}
