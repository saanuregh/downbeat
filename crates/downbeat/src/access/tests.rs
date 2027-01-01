use std::collections::BTreeSet;

use downbeat_client::types::AuditAction;

use super::*;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const INVOICING: AccessArea = AccessArea::named("invoicing");
const HEAVY: crate::Queue = crate::Queue::named("heavy");
const FAST: crate::Queue = crate::Queue::named("fast");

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
        .filter(|audit| {
            !matches!(
                audit,
                AuditAction::StartJoined | AuditAction::Event | AuditAction::GrantAccess | AuditAction::RevokeAccess
            )
        })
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

#[test]
fn access_admin_and_covers() {
    let admin = Access::admin();
    assert!(admin.can_view());
    assert!(admin.can_manage_access());
    assert!(admin.is_full_operator());
    assert!(!admin.is_plain_viewer());
    assert!(!admin.is_none());
    assert_eq!(admin.to_string(), "views everything; everywhere: every action; manages access grants");

    assert!(!Access::none().can_manage_access());
    assert!(!Access::viewer().can_manage_access());
    assert!(!Access::operator().can_manage_access());

    // Union propagates manage_access symmetrically.
    assert_eq!(Access::viewer().union(admin.clone()), admin);
    assert_eq!(admin.clone().union(Access::viewer()), admin);
    assert_eq!(Access::operator().union(admin.clone()), admin);

    // covers checks partial order across view, actions, areas, queues, and manage_access.
    assert!(admin.covers(&admin));
    assert!(admin.covers(&Access::operator()));
    assert!(admin.covers(&Access::viewer()));
    assert!(admin.covers(&Access::none()));
    assert!(!Access::operator().covers(&admin));
    assert!(Access::operator().covers(&Access::operator()));
    assert!(Access::operator().covers(&Access::viewer()));
    assert!(!Access::viewer().covers(&Access::operator()));

    let pay_start = Access::viewer().allow_in(PAYMENTS, Action::Start);
    let pay_all = Access::viewer().allow_in(PAYMENTS, Actions::ALL);
    let inv_start = Access::viewer().allow_in(INVOICING, Action::Start);
    let q_heavy = Access::viewer().allow_pause_queue(HEAVY);
    assert!(pay_all.covers(&pay_start));
    assert!(!pay_start.covers(&pay_all));
    assert!(!pay_all.covers(&inv_start));
    assert!(Access::operator().covers(&q_heavy));
    assert!(!pay_all.covers(&q_heavy));
}
