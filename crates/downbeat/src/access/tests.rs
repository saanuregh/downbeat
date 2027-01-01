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
const HEAVY: crate::Queue = crate::Queue::named("heavy");
const FAST: crate::Queue = crate::Queue::named("fast");

fn dummy_hook() -> AccessHook {
    Arc::new(|_| Box::pin(async { Ok(Access::operator()) }))
}

fn base_choice<'a>() -> AuthorityChoice<'a> {
    AuthorityChoice {
        roles: None,
        database_roles: false,
        local_role: None,
        access_for: None,
        has_access_areas: false,
        known_areas: BTreeSet::new(),
        known_queues: BTreeSet::new(),
        has_listen: true,
        local_mode: false,
        has_console: false,
        client_names: &[],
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
fn access_allow_pause_queue_algebra_normalization_and_display() {
    let write_only = Access::none().allow_pause_queue(HEAVY);
    assert!(!write_only.is_none());
    assert!(!write_only.can_view());
    assert!(!write_only.is_plain_viewer());
    assert!(!write_only.is_full_operator());
    assert!(write_only.has_any(Action::Pause));
    assert!(write_only.has_any(Action::Resume));
    assert!(!write_only.has_any(Action::Start));
    assert!(write_only.may_on_queue(Action::Pause, "heavy"));
    assert!(write_only.may_on_queue(Action::Resume, "heavy"));
    assert!(!write_only.may_on_queue(Action::Start, "heavy"));
    assert!(!write_only.may_on_queue(Action::Pause, "fast"));
    assert!(!write_only.may_everywhere(Action::Pause));
    assert!(!write_only.may_in(PAYMENTS, Action::Pause));
    assert_eq!(write_only.pause_queues().collect::<Vec<_>>(), vec![HEAVY]);

    let queue_viewer = Access::viewer().allow_pause_queue(HEAVY);
    assert!(queue_viewer.can_view());
    assert!(!queue_viewer.is_plain_viewer());
    assert!(!queue_viewer.is_full_operator());

    // Canonical normalization: Pause + Resume everywhere subsumes queue grants, while only one keeps it.
    assert_eq!(Access::operator().allow_pause_queue(HEAVY), Access::operator());
    let both_global = Access::none().allow_everywhere([Action::Pause, Action::Resume]);
    assert_eq!(write_only.clone().allow_everywhere([Action::Pause, Action::Resume]), both_global);
    assert_eq!(both_global.clone().allow_pause_queue(HEAVY), both_global);

    let pause_global_plus_q = Access::none().allow_everywhere(Action::Pause).allow_pause_queue(HEAVY);
    assert_eq!(pause_global_plus_q.pause_queues().collect::<Vec<_>>(), vec![HEAVY]);
    assert!(pause_global_plus_q.may_on_queue(Action::Resume, "heavy"));
    assert!(!pause_global_plus_q.may_everywhere(Action::Resume));
    assert_eq!(pause_global_plus_q.clone().allow_everywhere(Action::Resume), both_global);

    let resume_global_plus_q = Access::none().allow_everywhere(Action::Resume).allow_pause_queue(HEAVY);
    assert_eq!(resume_global_plus_q.pause_queues().collect::<Vec<_>>(), vec![HEAVY]);
    assert!(resume_global_plus_q.may_on_queue(Action::Pause, "heavy"));
    assert!(!resume_global_plus_q.may_everywhere(Action::Pause));

    // Union laws: commutative, associative, idempotent.
    let a = Access::viewer().allow_pause_queue(HEAVY);
    let b = Access::none().allow_pause_queue(FAST).allow_in(PAYMENTS, Action::Start);
    let c = Access::none().allow_everywhere(Action::Pause);
    assert_eq!(a.clone().union(b.clone()), b.clone().union(a.clone()));
    assert_eq!(a.clone().union(b.clone()).union(c.clone()), a.clone().union(b.clone().union(c.clone())));
    assert_eq!(a.clone().union(a.clone()), a);
    assert_eq!(write_only.clone().union(both_global.clone()), both_global);

    // Display formatting.
    assert_eq!(write_only.to_string(), "queue heavy: pause, resume");
    assert_eq!(queue_viewer.to_string(), "views everything; queue heavy: pause, resume");
    assert_eq!(
        Access::viewer().allow_in(PAYMENTS, Action::Start).allow_pause_queue(HEAVY).to_string(),
        "views everything; in payments: start; queue heavy: pause, resume"
    );
    assert_eq!(pause_global_plus_q.to_string(), "everywhere: pause; queue heavy: resume");
    assert_eq!(resume_global_plus_q.to_string(), "everywhere: resume; queue heavy: pause");
    assert_eq!(
        Access::viewer().allow_pause_queue(HEAVY).allow_pause_queue(FAST).to_string(),
        "views everything; queue fast: pause, resume; queue heavy: pause, resume"
    );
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
    const GHOST_QUEUE: crate::Queue = crate::Queue::named("ghost_queue");
    let known = BTreeSet::from([PAYMENTS]);
    let known_queues = BTreeSet::from([FAST]);
    let timeout = Duration::from_millis(50);

    let ok_auth = Authority::custom_with_timeout(
        Arc::new(|who| {
            Box::pin(async move {
                match who.key_name() {
                    Some("ops") => Ok(Access::operator()),
                    Some("queue_known") => Ok(Access::viewer().allow_pause_queue(FAST)),
                    Some("queue_ghost") => Ok(Access::viewer().allow_pause_queue(GHOST_QUEUE)),
                    _ => Ok(Access::viewer().allow_in(GHOST, Action::Start)),
                }
            })
        }),
        timeout,
        known.clone(),
        known_queues.clone(),
    );
    assert!(ok_auth.is_custom());
    assert_eq!(ok_auth.resolve(&Who::key("ops")).await, Ok(Access::operator()));

    // Unattached runtime area is recorded once in `warned_unattached`.
    assert_eq!(ok_auth.resolve(&Who::key("other")).await, Ok(Access::viewer().allow_in(GHOST, Action::Start)));
    if let Authority::Custom { warned_unattached, warned_unattached_queues, .. } = &ok_auth {
        assert_eq!(*warned_unattached.lock().unwrap(), BTreeSet::from([GHOST]));
        // Second call sees `GHOST` already recorded (insert returns false).
        assert_eq!(ok_auth.resolve(&Who::key("other")).await, Ok(Access::viewer().allow_in(GHOST, Action::Start)));
        assert!(!warned_unattached.lock().unwrap().insert(GHOST));

        // Known queue produces no warning.
        assert_eq!(ok_auth.resolve(&Who::key("queue_known")).await, Ok(Access::viewer().allow_pause_queue(FAST)));
        assert!(warned_unattached_queues.lock().unwrap().is_empty());

        // Unattached runtime queue is recorded once in `warned_unattached_queues`.
        assert_eq!(
            ok_auth.resolve(&Who::key("queue_ghost")).await,
            Ok(Access::viewer().allow_pause_queue(GHOST_QUEUE))
        );
        assert_eq!(*warned_unattached_queues.lock().unwrap(), BTreeSet::from([GHOST_QUEUE]));
        assert_eq!(
            ok_auth.resolve(&Who::key("queue_ghost")).await,
            Ok(Access::viewer().allow_pause_queue(GHOST_QUEUE))
        );
        assert!(!warned_unattached_queues.lock().unwrap().insert(GHOST_QUEUE));
    } else {
        panic!("expected Authority::Custom");
    }

    // Returned Err propagates as Err.
    let err_auth = Authority::custom_with_timeout(
        Arc::new(|_| Box::pin(async { Err("db down".to_owned()) })),
        timeout,
        known.clone(),
        known_queues.clone(),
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
        known_queues.clone(),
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
        known_queues,
    );
    let timeout_err = slow_auth.resolve(&Who::key("ops")).await.unwrap_err();
    assert!(timeout_err.contains("access_for timed out after 50ms"), "{timeout_err}");
}

#[test]
fn authority_selection_covers_valid_and_refused_combinations() {
    struct Refused<'a>(&'a str, EnvRoles, bool, bool, bool, &'a [&'a str], &'a str);

    let select = |roles, has_listen, local_mode, has_console, client_names| {
        select_authority(AuthorityChoice { roles, has_listen, local_mode, has_console, client_names, ..base_choice() })
    };

    assert!(matches!(
        select(None, true, false, false, &["reader"]),
        Ok(SelectedAuthority::Ready(Authority::Unrestricted))
    ));
    assert!(matches!(select(None, false, false, false, &[]), Ok(SelectedAuthority::Ready(Authority::Unrestricted))));
    assert!(matches!(
        select(None, true, true, false, &["local"]),
        Ok(SelectedAuthority::Ready(Authority::Unrestricted))
    ));

    let key_roles = EnvRoles::parse(Some("key:reader"), Some("key:ops")).unwrap().unwrap();
    let person_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
    let mixed_roles = EnvRoles::parse(Some("asha@example.com, key:reader"), None).unwrap().unwrap();

    assert!(matches!(
        select(Some(key_roles.clone()), true, false, false, &["reader", "ops"]),
        Ok(SelectedAuthority::Ready(Authority::Env(_)))
    ));
    assert!(matches!(
        select(Some(person_roles.clone()), true, false, true, &[]),
        Ok(SelectedAuthority::Ready(Authority::Env(_)))
    ));
    assert!(matches!(
        select(Some(mixed_roles), true, false, true, &["reader"]),
        Ok(SelectedAuthority::Ready(Authority::Env(_)))
    ));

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
    let selected = select_authority(AuthorityChoice {
        access_for: Some(dummy_hook()),
        has_access_areas: true,
        known_areas: BTreeSet::from([area]),
        ..base_choice()
    })
    .unwrap();
    assert!(selected.is_custom());
    assert!(!selected.is_database());
    assert!(matches!(selected, SelectedAuthority::Ready(Authority::Custom { .. })));

    assert!(matches!(
        select_authority(AuthorityChoice {
            access_for: Some(dummy_hook()),
            has_access_areas: true,
            known_areas: BTreeSet::from([area]),
            local_mode: true,
            ..base_choice()
        }),
        Ok(SelectedAuthority::Ready(Authority::Unrestricted))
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
        client_names: &["reader", "ops"],
        ..base_choice()
    })
    .unwrap_err();
    assert!(hook_plus_roles.contains("Definition::access_for"), "{hook_plus_roles}");
}

#[test]
fn local_role_parses_case_insensitively_and_refuses_invalid_without_echo() {
    use super::authority::LocalRole;

    for raw in ["viewer", "VIEWER", "  Viewer \n"] {
        let role = LocalRole::parse(raw).unwrap();
        assert_eq!(role, LocalRole::Viewer);
        assert_eq!(role.access(), Access::viewer());
        assert_eq!(role.as_str(), "viewer");
    }
    for raw in ["operator", "OPERATOR", "\tOperator  "] {
        let role = LocalRole::parse(raw).unwrap();
        assert_eq!(role, LocalRole::Operator);
        assert_eq!(role.access(), Access::operator());
        assert_eq!(role.as_str(), "operator");
    }
    for bad in ["", "   ", "admin", "secret-role-value"] {
        let err = LocalRole::parse(bad).unwrap_err();
        assert_eq!(err, format!("{} should be `viewer` or `operator`", env::LOCAL_ROLE));
        assert!(!err.contains("admin") && !err.contains("secret-role-value"), "{err}");
    }
}

#[tokio::test]
async fn authority_selection_and_resolution_handle_local_role() {
    use super::authority::LocalRole;

    let viewer = match select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some(LocalRole::Viewer),
        ..base_choice()
    })
    .unwrap()
    {
        SelectedAuthority::Ready(authority) => authority,
        SelectedAuthority::Database => panic!("expected Ready"),
    };
    assert!(matches!(viewer, Authority::Local(LocalRole::Viewer)));
    assert_eq!(viewer.resolve(&Who::key("local")).await, Ok(Access::viewer()));
    assert_eq!(viewer.local_access(), Access::viewer());

    let operator = match select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some(LocalRole::Operator),
        ..base_choice()
    })
    .unwrap()
    {
        SelectedAuthority::Ready(authority) => authority,
        SelectedAuthority::Database => panic!("expected Ready"),
    };
    assert!(matches!(operator, Authority::Local(LocalRole::Operator)));
    assert_eq!(operator.resolve(&Who::key("local")).await, Ok(Access::operator()));
    assert_eq!(operator.local_access(), Access::operator());
    assert_eq!(Authority::Unrestricted.local_access(), Access::operator());

    // Local mode with DOWNBEAT_LOCAL_ROLE still bypasses Definition::access_for.
    let area = AccessArea::named("payments");
    let bypassed = select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some(LocalRole::Viewer),
        access_for: Some(dummy_hook()),
        has_access_areas: true,
        known_areas: BTreeSet::from([area]),
        ..base_choice()
    })
    .unwrap();
    assert!(matches!(bypassed, SelectedAuthority::Ready(Authority::Local(LocalRole::Viewer))));

    // Refused when DOWNBEAT_LOCAL is not enabled.
    let non_local =
        select_authority(AuthorityChoice { local_mode: false, local_role: Some(LocalRole::Viewer), ..base_choice() })
            .unwrap_err();
    assert!(non_local.contains(env::LOCAL_ROLE) && non_local.contains("DOWNBEAT_LOCAL=true"), "{non_local}");

    // Missing Definition::access_for for declared areas is still refused first.
    let missing_hook = select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some(LocalRole::Viewer),
        has_access_areas: true,
        known_areas: BTreeSet::from([area]),
        ..base_choice()
    })
    .unwrap_err();
    assert!(missing_hook.contains("Definition::access_for is not set"), "{missing_hook}");

    // DOWNBEAT_ROLE_* alongside DOWNBEAT_LOCAL=true is still refused even with DOWNBEAT_LOCAL_ROLE.
    let key_roles = EnvRoles::parse(Some("key:local"), None).unwrap().unwrap();
    let with_env_roles = select_authority(AuthorityChoice {
        roles: Some(key_roles),
        local_mode: true,
        local_role: Some(LocalRole::Viewer),
        client_names: &["local"],
        ..base_choice()
    })
    .unwrap_err();
    assert!(with_env_roles.contains(env::LOCAL), "{with_env_roles}");
}

#[tokio::test]
async fn authority_selection_handles_database_roles_and_conflicts() {
    use super::authority::LocalRole;

    // Valid selection: RPC-only with unmapped keys, console-only, and both.
    for (has_console, client_names) in [(false, &["unmapped"][..]), (true, &[][..]), (true, &["a", "b"][..])] {
        let selected =
            select_authority(AuthorityChoice { database_roles: true, has_console, client_names, ..base_choice() })
                .unwrap();
        assert!(selected.is_database());
        assert!(!selected.is_custom());
        assert!(matches!(selected, SelectedAuthority::Database));
    }

    // Attaching a pool produces Authority::Database with redacted Debug output.
    let pool = sqlx::PgPool::connect_lazy("postgres://user:supersecret@127.0.0.1:5432/downbeat").unwrap();
    let authority = SelectedAuthority::Database.into_authority(pool.clone());
    assert_eq!(format!("{authority:?}"), "Authority::Database");
    assert!(!format!("{authority:?}").contains("supersecret"));

    // Ready selection ignores the pool and returns the wrapped authority.
    let ready = SelectedAuthority::Ready(Authority::Unrestricted).into_authority(pool);
    assert_eq!(format!("{ready:?}"), "Authority::Unrestricted");

    // Conflict refusals in order.
    let with_local =
        select_authority(AuthorityChoice { database_roles: true, local_mode: true, ..base_choice() }).unwrap_err();
    assert_eq!(with_local, "DOWNBEAT_DATABASE_ROLES=true cannot be used with DOWNBEAT_LOCAL=true");

    let key_roles = EnvRoles::parse(Some("key:reader"), None).unwrap().unwrap();
    let with_roles = select_authority(AuthorityChoice {
        database_roles: true,
        roles: Some(key_roles),
        client_names: &["reader"],
        ..base_choice()
    })
    .unwrap_err();
    assert_eq!(
        with_roles,
        "DOWNBEAT_DATABASE_ROLES=true cannot be used with DOWNBEAT_ROLE_VIEWER or DOWNBEAT_ROLE_OPERATOR"
    );

    let with_hook =
        select_authority(AuthorityChoice { database_roles: true, access_for: Some(dummy_hook()), ..base_choice() })
            .unwrap_err();
    assert_eq!(with_hook, "DOWNBEAT_DATABASE_ROLES=true cannot be used when Definition::access_for is set");

    let without_listen =
        select_authority(AuthorityChoice { database_roles: true, has_listen: false, ..base_choice() }).unwrap_err();
    assert_eq!(without_listen, "DOWNBEAT_DATABASE_ROLES=true requires DOWNBEAT_LISTEN to be set");

    // Access areas without Definition::access_for is still refused first.
    let areas_without_hook = select_authority(AuthorityChoice {
        database_roles: true,
        has_access_areas: true,
        known_areas: BTreeSet::from([PAYMENTS]),
        ..base_choice()
    })
    .unwrap_err();
    assert_eq!(areas_without_hook, MISSING_ACCESS_FOR);

    // DOWNBEAT_LOCAL_ROLE without DOWNBEAT_LOCAL=true is still refused before database_roles checks.
    let local_role_without_local = select_authority(AuthorityChoice {
        database_roles: true,
        local_role: Some(LocalRole::Viewer),
        local_mode: false,
        ..base_choice()
    })
    .unwrap_err();
    assert!(local_role_without_local.contains(env::LOCAL_ROLE), "{local_role_without_local}");
}
