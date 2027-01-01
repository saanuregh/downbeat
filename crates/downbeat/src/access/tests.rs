use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use downbeat_client::types::AuditAction;

use super::roles::EnvRoles;
use super::*;
use crate::definition::AccessHook;
use crate::env;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const INVOICING: AccessArea = AccessArea::named("invoicing");

fn dummy_hook() -> AccessHook {
    Arc::new(|_| Box::pin(async { Ok(Access::operator()) }))
}

fn base_choice<'a>() -> AuthorityChoice<'a> {
    AuthorityChoice {
        roles: None,
        access_for: None,
        has_access_areas: false,
        known_areas: BTreeSet::new(),
        has_listen: true,
        local_mode: false,
        has_console: false,
        api_key_names: &[],
    }
}

#[test]
fn access_area_valid_and_invalid_names() {
    assert_eq!(PAYMENTS.name(), "payments");
    assert_eq!(format!("{PAYMENTS}"), "payments");
    assert_eq!(format!("{PAYMENTS:?}"), "\"payments\"");
    assert_eq!(AccessArea::named("ops_team-2").name(), "ops_team-2");

    for bad in ["", "pay ments", "a,b", "a=1", "é", "a/b"] {
        assert!(std::panic::catch_unwind(|| AccessArea::named(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn who_constructors_and_accessors() {
    let person = Who::person("asha@example.com", "sub-123").with_groups(["ops", "payments#prod"]);
    assert_eq!(person.email(), Some("asha@example.com"));
    assert_eq!(person.subject(), Some("sub-123"));
    assert_eq!(person.groups(), &["ops", "payments#prod"]);
    assert!(person.in_group("ops"));
    assert!(person.in_group("payments#prod"));
    assert!(!person.in_group("OPS"));
    assert_eq!(person.key_name(), None);

    let key = Who::key("ci-bot").with_groups(["ignored"]);
    assert_eq!(key.email(), None);
    assert_eq!(key.subject(), None);
    assert!(key.groups().is_empty());
    assert!(!key.in_group("ignored"));
    assert_eq!(key.key_name(), Some("ci-bot"));
}

#[test]
fn action_matches_requestable_audit_actions_one_to_one() {
    let mapped: BTreeSet<&str> = Action::ALL
        .iter()
        .map(|&action| {
            let audit = AuditAction::from(action);
            assert_eq!(action.as_str(), audit.as_str());
            assert_eq!(action.to_string(), action.as_str());
            assert_eq!(action.as_str().parse::<Action>(), Ok(action));
            audit.as_str()
        })
        .collect();

    let expected: BTreeSet<&str> = AuditAction::ALL
        .iter()
        .copied()
        .filter(|audit| !matches!(audit, AuditAction::StartJoined | AuditAction::Event))
        .map(AuditAction::as_str)
        .collect();

    assert_eq!(mapped, expected);
    assert_eq!(Action::ALL.len(), 12);

    for bad in ["unknown", "view", "Start", "bogus", "start_joined", "event", ""] {
        let err = bad.parse::<Action>().unwrap_err();
        assert_eq!(err.word, bad);
        assert!(err.to_string().contains(bad), "{err}");
    }
}

#[test]
fn actions_bitset_operations() {
    assert!(Actions::NONE.is_empty());
    assert!(!Actions::ALL.is_empty());
    for &action in Action::ALL {
        assert!(!Actions::NONE.contains(action));
        assert!(Actions::ALL.contains(action));
    }

    let single = Actions::from(Action::Start);
    assert!(single.contains(Action::Start));
    assert!(!single.contains(Action::Retry));

    let pair = Actions::from([Action::Start, Action::Retry]);
    assert_eq!(pair, Actions::of(&[Action::Start, Action::Retry]));
    assert_eq!(pair.without(Action::Retry), single);
    assert_eq!(single.with(Action::Retry), pair);

    let collected: Actions = [Action::Pause, Action::Resume].into_iter().collect();
    assert_eq!(collected, Actions::of(&[Action::Pause, Action::Resume]));
    assert_eq!(format!("{collected:?}"), "{Pause, Resume}");
}

#[test]
fn access_normalization_and_algebra() {
    assert!(Access::none().is_none());
    assert!(!Access::none().can_view());
    assert!(Access::viewer().is_plain_viewer());
    assert!(!Access::viewer().is_full_operator());
    assert!(Access::operator().is_full_operator());
    assert!(!Access::operator().is_plain_viewer());

    assert_eq!(Access::operator().allow_in(PAYMENTS, Action::Start), Access::operator());
    assert_eq!(Access::none().allow_in(PAYMENTS, Actions::NONE), Access::none());

    let a = Access::viewer().allow_in(PAYMENTS, [Action::Start, Action::Retry]).allow_everywhere(Action::Start);
    let b = Access::viewer().allow_everywhere(Action::Start).allow_in(PAYMENTS, Action::Retry);
    assert_eq!(a, b);
    assert!(a.may_everywhere(Action::Start));
    assert!(a.may_in(INVOICING, Action::Start));
    assert!(a.may_in(PAYMENTS, Action::Retry));
    assert!(!a.may_in(INVOICING, Action::Retry));
    assert!(a.has_any(Action::Retry));
    assert!(!a.has_any(Action::Pause));
    assert_eq!(a.areas().collect::<Vec<_>>(), vec![PAYMENTS]);
    assert_eq!(a.areas_for(Action::Start), Vec::<AccessArea>::new());
    assert_eq!(a.areas_for(Action::Retry), vec![PAYMENTS]);

    let c = Access::none().allow_in(INVOICING, Action::Pause);
    assert_eq!(a.clone().union(c.clone()), c.clone().union(a.clone()));
    assert_eq!(a.clone().union(a.clone()), a);
    let collected: Access = [Access::viewer(), c.clone()].into_iter().collect();
    assert_eq!(collected, Access::viewer().union(c));
}

#[test]
fn access_display_formatting() {
    assert_eq!(Access::none().to_string(), "no access");
    assert_eq!(Access::viewer().to_string(), "views everything");
    assert_eq!(Access::operator().to_string(), "views everything; everywhere: every action");
    assert_eq!(
        Access::viewer().allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded)).to_string(),
        "views everything; in payments: every action except mark_succeeded"
    );
    assert_eq!(
        Access::viewer()
            .allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded).without(Action::Pause))
            .to_string(),
        "views everything; in payments: every action except mark_succeeded, pause"
    );
    assert_eq!(Access::none().allow_in(INVOICING, Action::Start).to_string(), "in invoicing: start");
}

#[test]
fn access_result_conversions() {
    assert_eq!(Access::viewer().into_access_result(), Ok(Access::viewer()));
    let ok: Result<Access, &str> = Ok(Access::operator());
    assert_eq!(ok.into_access_result(), Ok(Access::operator()));
    let err: Result<Access, &str> = Err("lookup failed");
    assert_eq!(err.into_access_result(), Err("lookup failed".to_owned()));
}

#[tokio::test]
async fn custom_authority_handles_ok_err_panic_timeout_and_warns_once_for_unattached_area() {
    const GHOST: AccessArea = AccessArea::named("ghost");
    let known = BTreeSet::from([PAYMENTS]);
    let timeout = Duration::from_millis(50);

    let ok_auth = Authority::custom_with_timeout(
        Arc::new(|who| {
            Box::pin(async move {
                if who.key_name() == Some("ops") {
                    Ok(Access::operator())
                } else {
                    Ok(Access::viewer().allow_in(GHOST, Action::Start))
                }
            })
        }),
        timeout,
        known.clone(),
    );
    assert!(ok_auth.is_custom());
    assert_eq!(ok_auth.resolve(&Who::key("ops")).await, Ok(Access::operator()));

    // Unattached runtime area is recorded once in `warned_unattached`.
    assert_eq!(ok_auth.resolve(&Who::key("other")).await, Ok(Access::viewer().allow_in(GHOST, Action::Start)));
    if let Authority::Custom { warned_unattached, .. } = &ok_auth {
        assert_eq!(*warned_unattached.lock().unwrap(), BTreeSet::from([GHOST]));
        // Second call sees `GHOST` already recorded (insert returns false).
        assert_eq!(ok_auth.resolve(&Who::key("other")).await, Ok(Access::viewer().allow_in(GHOST, Action::Start)));
        assert!(!warned_unattached.lock().unwrap().insert(GHOST));
    } else {
        panic!("expected Authority::Custom");
    }

    // Returned Err propagates as Err.
    let err_auth = Authority::custom_with_timeout(
        Arc::new(|_| Box::pin(async { Err("db down".to_owned()) })),
        timeout,
        known.clone(),
    );
    assert_eq!(err_auth.resolve(&Who::key("ops")).await, Err("db down".to_owned()));

    // Panic inside async future is caught by guarded_async and returned as Err.
    let panic_auth = Authority::custom_with_timeout(
        Arc::new(|_| {
            Box::pin(async {
                panic!("hook boom");
            })
        }),
        timeout,
        known.clone(),
    );
    let panic_err = panic_auth.resolve(&Who::key("ops")).await.unwrap_err();
    assert!(panic_err.contains("access_for panicked: hook boom"), "{panic_err}");

    // Slow future hits the timeout and returns Err.
    let slow_auth = Authority::custom_with_timeout(
        Arc::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(Access::operator())
            })
        }),
        timeout,
        known,
    );
    let timeout_err = slow_auth.resolve(&Who::key("ops")).await.unwrap_err();
    assert!(timeout_err.contains("access_for timed out after 50ms"), "{timeout_err}");
}

#[test]
fn authority_selection_covers_valid_and_refused_combinations() {
    struct Refused<'a>(&'a str, EnvRoles, bool, bool, bool, &'a [&'a str], &'a str);

    let select = |roles, has_listen, local_mode, has_console, api_key_names| {
        select_authority(AuthorityChoice { roles, has_listen, local_mode, has_console, api_key_names, ..base_choice() })
    };

    assert!(matches!(select(None, true, false, false, &["reader"]), Ok(Authority::Unrestricted)));
    assert!(matches!(select(None, false, false, false, &[]), Ok(Authority::Unrestricted)));
    assert!(matches!(select(None, true, true, false, &["local"]), Ok(Authority::Unrestricted)));

    let key_roles = EnvRoles::parse(Some("key:reader"), Some("key:ops")).unwrap().unwrap();
    let person_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
    let mixed_roles = EnvRoles::parse(Some("asha@example.com, key:reader"), None).unwrap().unwrap();

    assert!(matches!(select(Some(key_roles.clone()), true, false, false, &["reader", "ops"]), Ok(Authority::Env(_))));
    assert!(matches!(select(Some(person_roles.clone()), true, false, true, &[]), Ok(Authority::Env(_))));
    assert!(matches!(select(Some(mixed_roles), true, false, true, &["reader"]), Ok(Authority::Env(_))));

    let refused_cases = [
        Refused("unmapped API key", key_roles.clone(), true, false, false, &["reader", "ops", "orphan"], "orphan"),
        Refused("unknown key in role var", key_roles.clone(), true, false, false, &["reader"], env::ROLE_OPERATOR),
        Refused("local mode with roles", key_roles.clone(), true, true, false, &["reader", "ops"], env::LOCAL),
        Refused("roles without listen", key_roles.clone(), false, false, false, &[], env::LISTEN),
        Refused("console without person rules", key_roles, true, false, true, &["reader", "ops"], env::CONSOLE_URL),
        Refused("person rules without console", person_roles, true, false, false, &[], env::CONSOLE_URL),
    ];

    for Refused(label, roles, has_listen, local_mode, has_console, keys, expected) in refused_cases {
        let err = select(Some(roles), has_listen, local_mode, has_console, keys).unwrap_err();
        assert!(err.contains(expected), "{label}: expected {expected:?} in {err:?}");
    }
}

#[test]
fn authority_selection_handles_tier2_hook_and_areas() {
    let area = AccessArea::named("payments");
    assert!(matches!(
        select_authority(AuthorityChoice {
            access_for: Some(dummy_hook()),
            has_access_areas: true,
            known_areas: BTreeSet::from([area]),
            ..base_choice()
        }),
        Ok(Authority::Custom { .. })
    ));
    assert!(matches!(
        select_authority(AuthorityChoice {
            access_for: Some(dummy_hook()),
            has_access_areas: true,
            known_areas: BTreeSet::from([area]),
            local_mode: true,
            ..base_choice()
        }),
        Ok(Authority::Unrestricted)
    ));

    let areas_only_err = select_authority(AuthorityChoice {
        has_access_areas: true,
        known_areas: BTreeSet::from([area]),
        ..base_choice()
    })
    .unwrap_err();
    assert!(areas_only_err.contains("Definition::access_for is not set"), "{areas_only_err}");

    let key_roles = EnvRoles::parse(Some("key:reader"), Some("key:ops")).unwrap().unwrap();
    let hook_plus_roles = select_authority(AuthorityChoice {
        roles: Some(key_roles),
        access_for: Some(dummy_hook()),
        api_key_names: &["reader", "ops"],
        ..base_choice()
    })
    .unwrap_err();
    assert!(hook_plus_roles.contains("Definition::access_for"), "{hook_plus_roles}");
}
