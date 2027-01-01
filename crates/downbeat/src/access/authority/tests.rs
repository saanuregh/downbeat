use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use super::*;
use crate::access::Action;
use crate::env;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const FAST: Queue = Queue::named("fast");

static EMPTY_ROLES: LazyLock<BTreeMap<String, Access>> = LazyLock::new(BTreeMap::new);

fn dummy_hook() -> AccessHook {
    Arc::new(|_| Box::pin(async { Ok(Access::operator()) }))
}

fn lazy_pool() -> sqlx::PgPool {
    sqlx::PgPool::connect_lazy("postgres://user:supersecret@127.0.0.1:5432/downbeat").unwrap()
}

fn base_choice<'a>() -> AuthorityChoice<'a> {
    AuthorityChoice {
        roles: None,
        database_roles: false,
        local_role: None,
        access_for: None,
        defined_roles: &EMPTY_ROLES,
        has_access_areas: false,
        known_areas: BTreeSet::new(),
        known_queues: BTreeSet::new(),
        has_listen: true,
        local_mode: false,
        has_console: false,
        client_names: &[],
    }
}

#[tokio::test]
async fn custom_authority_handles_ok_err_panic_timeout_and_warns_once_for_unattached_area() {
    const GHOST: AccessArea = AccessArea::named("ghost");
    const GHOST_QUEUE: Queue = Queue::named("ghost_queue");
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
    assert!(ok_auth.requires_cookie_subject());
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
    let empty = BTreeMap::new();
    for raw in ["viewer", "VIEWER", "  Viewer \n"] {
        let (name, access) = resolve_local_role(raw, &empty).unwrap();
        assert_eq!(name, "viewer");
        assert_eq!(access, Access::viewer());
    }
    for raw in ["operator", "OPERATOR", "\tOperator  "] {
        let (name, access) = resolve_local_role(raw, &empty).unwrap();
        assert_eq!(name, "operator");
        assert_eq!(access, Access::operator());
    }
    for bad in ["", "   ", "admin", "secret-role-value"] {
        let err = resolve_local_role(bad, &empty).unwrap_err();
        assert_eq!(err, format!("{} should be `viewer` or `operator`", env::LOCAL_ROLE));
        assert!(!err.contains("admin") && !err.contains("secret-role-value"), "{err}");
    }

    let pay_ops = Access::viewer().allow_in(PAYMENTS, Action::Start);
    let defined = BTreeMap::from([("payments_ops".to_owned(), pay_ops.clone())]);
    assert_eq!(resolve_local_role("  payments_ops ", &defined), Ok(("payments_ops".to_owned(), pay_ops)));
    for bad in ["", "admin", "PAYMENTS_OPS", "secret-role-value"] {
        let err = resolve_local_role(bad, &defined).unwrap_err();
        assert_eq!(err, format!("{} should be one of `viewer`, `operator`, `payments_ops`", env::LOCAL_ROLE));
        assert!(!err.contains("admin") && !err.contains("secret-role-value"), "{err}");
    }
}

#[tokio::test]
async fn authority_selection_and_resolution_handle_local_role() {
    let viewer = match select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some("viewer".to_owned()),
        ..base_choice()
    })
    .unwrap()
    {
        SelectedAuthority::Ready(authority) => authority,
        SelectedAuthority::Database(_) => panic!("expected Ready"),
    };
    assert!(matches!(&viewer, Authority::Local { name, access } if name == "viewer" && *access == Access::viewer()));
    assert_eq!(viewer.resolve(&Who::key("local")).await, Ok(Access::viewer()));
    assert_eq!(viewer.local_access(), Access::viewer());

    let operator = match select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some("operator".to_owned()),
        ..base_choice()
    })
    .unwrap()
    {
        SelectedAuthority::Ready(authority) => authority,
        SelectedAuthority::Database(_) => panic!("expected Ready"),
    };
    assert!(
        matches!(&operator, Authority::Local { name, access } if name == "operator" && *access == Access::operator())
    );
    assert_eq!(operator.resolve(&Who::key("local")).await, Ok(Access::operator()));
    assert_eq!(operator.local_access(), Access::operator());
    assert_eq!(Authority::Unrestricted.local_access(), Access::operator());

    // Local mode with DOWNBEAT_LOCAL_ROLE still bypasses Definition::access_for.
    let area = AccessArea::named("payments");
    let bypassed = select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some("viewer".to_owned()),
        access_for: Some(dummy_hook()),
        has_access_areas: true,
        known_areas: BTreeSet::from([area]),
        ..base_choice()
    })
    .unwrap();
    assert!(matches!(
        bypassed,
        SelectedAuthority::Ready(Authority::Local { ref name, ref access })
            if name == "viewer" && *access == Access::viewer()
    ));

    // Refused when DOWNBEAT_LOCAL is not enabled.
    let non_local =
        select_authority(AuthorityChoice { local_mode: false, local_role: Some("viewer".to_owned()), ..base_choice() })
            .unwrap_err();
    assert!(non_local.contains(env::LOCAL_ROLE) && non_local.contains("DOWNBEAT_LOCAL=true"), "{non_local}");

    // Missing Definition::access_for for declared areas is still refused first.
    let missing_hook = select_authority(AuthorityChoice {
        local_mode: true,
        local_role: Some("viewer".to_owned()),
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
        local_role: Some("viewer".to_owned()),
        client_names: &["local"],
        ..base_choice()
    })
    .unwrap_err();
    assert!(with_env_roles.contains(env::LOCAL), "{with_env_roles}");
}

#[tokio::test]
async fn authority_selection_handles_database_roles_and_conflicts() {
    // Valid selection: RPC-only with unmapped keys, console-only, and both.
    for (has_console, client_names) in [(false, &["unmapped"][..]), (true, &[][..]), (true, &["a", "b"][..])] {
        let selected =
            select_authority(AuthorityChoice { database_roles: true, has_console, client_names, ..base_choice() })
                .unwrap();
        assert!(matches!(selected, SelectedAuthority::Database(_)));
    }

    // Attaching a pool produces Authority::Database with redacted Debug output.
    let pool = lazy_pool();
    let authority = SelectedAuthority::Database(Arc::new(BTreeMap::new())).into_authority(pool.clone());
    assert!(authority.is_database());
    assert_eq!(authority.database_roles(), Some(&BTreeMap::new()));
    assert_eq!(format!("{authority:?}"), "Authority::Database");
    assert!(!format!("{authority:?}").contains("supersecret"));

    // Ready selection ignores the pool and returns the wrapped authority.
    let ready = SelectedAuthority::Ready(Authority::Unrestricted).into_authority(pool);
    assert!(!ready.is_database());
    assert_eq!(ready.database_roles(), None);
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

    // Access areas without Definition::access_for or Definition::role is still refused first.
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
        local_role: Some("viewer".to_owned()),
        local_mode: false,
        ..base_choice()
    })
    .unwrap_err();
    assert!(local_role_without_local.contains(env::LOCAL_ROLE), "{local_role_without_local}");
}

#[tokio::test]
async fn authority_selection_handles_defined_custom_roles() {
    let pay_ops = Access::viewer().allow_in(PAYMENTS, Action::Start);
    let defined = BTreeMap::from([("payments_ops".to_owned(), pay_ops.clone())]);

    // Defined custom roles satisfy has_access_areas under DOWNBEAT_DATABASE_ROLES=true.
    let selected = select_authority(AuthorityChoice {
        database_roles: true,
        defined_roles: &defined,
        has_access_areas: true,
        known_areas: BTreeSet::from([PAYMENTS]),
        ..base_choice()
    })
    .unwrap();
    let authority = selected.into_authority(lazy_pool());
    assert!(authority.is_database());
    assert_eq!(authority.database_roles(), Some(&defined));
    assert_eq!(format!("{authority:?}"), "Authority::Database");

    // Refused with DOWNBEAT_ROLE_*.
    let key_roles = EnvRoles::parse(Some("key:reader"), None).unwrap().unwrap();
    let env_conflict = select_authority(AuthorityChoice {
        roles: Some(key_roles),
        defined_roles: &defined,
        client_names: &["reader"],
        ..base_choice()
    })
    .unwrap_err();
    assert!(env_conflict.contains(env::ROLE_VIEWER) && env_conflict.contains("Definition::role"), "{env_conflict}");

    // Refused when listening without DOWNBEAT_DATABASE_ROLES=true and without local_mode.
    let silent_bypass = select_authority(AuthorityChoice {
        defined_roles: &defined,
        has_listen: true,
        database_roles: false,
        local_mode: false,
        ..base_choice()
    })
    .unwrap_err();
    assert!(
        silent_bypass.contains("Definition::role") && silent_bypass.contains("DOWNBEAT_DATABASE_ROLES=true"),
        "{silent_bypass}"
    );

    // Allowed without listener (schedule-only server).
    assert!(matches!(
        select_authority(AuthorityChoice { defined_roles: &defined, has_listen: false, ..base_choice() }),
        Ok(SelectedAuthority::Ready(Authority::Unrestricted))
    ));

    // Local mode without DOWNBEAT_LOCAL_ROLE bypasses Definition::role cleanly.
    assert!(matches!(
        select_authority(AuthorityChoice {
            defined_roles: &defined,
            local_mode: true,
            has_access_areas: true,
            known_areas: BTreeSet::from([PAYMENTS]),
            ..base_choice()
        }),
        Ok(SelectedAuthority::Ready(Authority::Unrestricted))
    ));

    // Local mode with DOWNBEAT_LOCAL_ROLE resolves a custom role and refuses admin/unknown.
    let local_custom = match select_authority(AuthorityChoice {
        defined_roles: &defined,
        local_mode: true,
        local_role: Some("payments_ops".to_owned()),
        has_access_areas: true,
        known_areas: BTreeSet::from([PAYMENTS]),
        ..base_choice()
    })
    .unwrap()
    {
        SelectedAuthority::Ready(auth) => auth,
        SelectedAuthority::Database(_) => panic!("expected Ready"),
    };
    assert_eq!(local_custom.resolve(&Who::key("local")).await, Ok(pay_ops.clone()));
    assert_eq!(local_custom.local_access(), pay_ops);

    let refused_admin = select_authority(AuthorityChoice {
        defined_roles: &defined,
        local_mode: true,
        local_role: Some("admin".to_owned()),
        ..base_choice()
    })
    .unwrap_err();
    assert!(refused_admin.contains("`payments_ops`") && !refused_admin.contains("admin"), "{refused_admin}");
}

#[test]
fn access_settings_external_console_admission() {
    let empty = AccessSettings { roles: None, database_roles: false, local_role: None };
    assert!(!empty.has_external_console_admission(false));
    assert!(empty.has_external_console_admission(true));

    let local_only = AccessSettings { roles: None, database_roles: false, local_role: Some("viewer".to_owned()) };
    assert!(!local_only.has_external_console_admission(false));

    let db = AccessSettings { roles: None, database_roles: true, local_role: None };
    assert!(db.has_external_console_admission(false));

    let key_only = AccessSettings {
        roles: EnvRoles::parse(Some("key:reader"), None).unwrap(),
        database_roles: false,
        local_role: None,
    };
    assert!(!key_only.has_external_console_admission(false));
    assert!(key_only.has_external_console_admission(true));

    let person_role = AccessSettings {
        roles: EnvRoles::parse(Some("asha@example.com"), None).unwrap(),
        database_roles: false,
        local_role: None,
    };
    assert!(person_role.has_external_console_admission(false));
}

#[tokio::test]
async fn authority_policy_flags_and_cookie_subject_across_all_variants() {
    let env = Authority::Env(EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap());
    let db = Authority::Database { pool: lazy_pool(), roles: Arc::new(BTreeMap::new()) };
    let custom = Authority::custom(dummy_hook(), BTreeSet::new(), BTreeSet::new());
    let local_viewer = Authority::Local { name: "viewer".to_owned(), access: Access::viewer() };
    let local_operator = Authority::Local { name: "operator".to_owned(), access: Access::operator() };

    assert!(!Authority::Unrestricted.enforces_access());
    assert!(local_viewer.enforces_access());
    assert!(local_operator.enforces_access());
    assert!(env.enforces_access());
    assert!(db.enforces_access());
    assert!(custom.enforces_access());

    assert!(!Authority::Unrestricted.requires_cookie_subject());
    assert!(!local_viewer.requires_cookie_subject());
    assert!(!env.requires_cookie_subject());
    assert!(!db.requires_cookie_subject());
    assert!(custom.requires_cookie_subject());

    assert_eq!(Authority::Unrestricted.cookie_subject("sub-1"), None);
    assert_eq!(local_viewer.cookie_subject("sub-1"), None);
    assert_eq!(local_operator.cookie_subject("sub-1"), None);
    assert_eq!(env.cookie_subject("sub-1").as_deref(), Some("sub-1"));
    assert_eq!(db.cookie_subject("sub-1").as_deref(), Some("sub-1"));
    assert_eq!(custom.cookie_subject("sub-1").as_deref(), Some("sub-1"));
}

#[tokio::test]
async fn authority_filter_cookie_groups_covers_all_modes() {
    let raw = vec![
        "zeta".to_owned(),
        "ops".to_owned(),
        "corp".to_owned(),
        "viewers".to_owned(),
        "ops".to_owned(),
        "alpha".to_owned(),
    ];
    let allowed = vec!["corp".to_owned(), "missing".to_owned()];
    let local_viewer = Authority::Local { name: "viewer".to_owned(), access: Access::viewer() };
    let local_operator = Authority::Local { name: "operator".to_owned(), access: Access::operator() };

    assert!(Authority::Unrestricted.filter_cookie_groups(&allowed, true, raw.clone()).await.unwrap().is_empty());
    assert!(local_viewer.filter_cookie_groups(&allowed, true, raw.clone()).await.unwrap().is_empty());
    assert!(local_operator.filter_cookie_groups(&allowed, true, raw.clone()).await.unwrap().is_empty());

    let env = Authority::Env(EnvRoles::parse(Some("group:viewers"), Some("group:ops")).unwrap().unwrap());
    assert_eq!(
        env.filter_cookie_groups(&allowed, false, raw.clone()).await.unwrap(),
        vec!["corp".to_owned(), "ops".to_owned(), "viewers".to_owned()]
    );

    // Empty raw_groups under Database short-circuits without hitting Postgres.
    let db = Authority::Database { pool: lazy_pool(), roles: Arc::new(BTreeMap::new()) };
    assert!(db.filter_cookie_groups(&allowed, false, Vec::new()).await.unwrap().is_empty());

    let custom = Authority::custom(dummy_hook(), BTreeSet::new(), BTreeSet::new());
    assert_eq!(
        custom.filter_cookie_groups(&[], true, raw.clone()).await.unwrap(),
        vec!["alpha".to_owned(), "corp".to_owned(), "ops".to_owned(), "viewers".to_owned(), "zeta".to_owned()]
    );
    assert_eq!(custom.filter_cookie_groups(&allowed, false, raw.clone()).await.unwrap(), vec!["corp".to_owned()]);
    assert!(custom.filter_cookie_groups(&[], false, raw).await.unwrap().is_empty());
}
