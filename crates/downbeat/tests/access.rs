//! Tier 2 access control checks through the public API: `Definition::access_for`,
//! `AccessArea` inspection in `testing::check`, `CheckedTask.areas`, `Checked::areas()`,
//! `Checked::allows()`, duplicate hook rejection, areas-without-hook rejection in `check` while
//! `Schedules` and `Simulator` keep working on partial definitions, and unscoped task handling.

use std::collections::BTreeSet;

use downbeat::access::{Access, AccessArea, Action, Actions, Who};
use downbeat::prelude::*;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const INVOICING: AccessArea = AccessArea::named("invoicing");
const FINANCE: AccessArea = AccessArea::named("finance");

#[task]
async fn charge_card(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn send_invoice(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn reconcile_ledger(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn global_cleanup(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn decide_access(who: &Who) -> Access {
    if who.key_name() == Some("billing-bot") {
        return Access::none().allow_in(INVOICING, Action::Start);
    }
    if who.in_group("payments-ops") {
        return Access::viewer().allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded));
    }
    if who.email() == Some("admin@example.com") {
        return Access::operator();
    }
    Access::none()
}

fn scoped_definition(with_hook: bool, include_unscoped: bool) -> Definition {
    let mut def = Definition::new("UTC")
        .pipeline("billing", |p| {
            p.access_area(PAYMENTS);
            p.task(charge_card).schedule(daily_at([time!("09:00")]));
            p.task(send_invoice).after(charge_card).access_area(INVOICING);
        })
        .pipeline("ledger", |p| {
            p.task(reconcile_ledger).access_area(FINANCE);
        });
    if include_unscoped {
        def = def.pipeline("ops", |p| {
            p.task(global_cleanup);
        });
    }
    if with_hook {
        def = def.access_for(|who| async move { decide_access(&who) });
    }
    def
}

#[test]
fn access_hook_outputs_and_checked_helpers_work_together() {
    let checked = downbeat::testing::check(scoped_definition(true, true)).expect("valid scoped definition");
    assert!(checked.warnings.is_empty(), "unscoped tasks must produce zero warnings: {:?}", checked.warnings);

    // Order-independent set of all declared areas.
    assert_eq!(checked.areas(), &BTreeSet::from([FINANCE, INVOICING, PAYMENTS]));

    // Per-task sorted areas.
    assert_eq!(checked.task(charge_card).areas, vec![PAYMENTS]);
    assert_eq!(checked.task(send_invoice).areas, vec![INVOICING, PAYMENTS]);
    assert_eq!(checked.task(reconcile_ledger).areas, vec![FINANCE]);
    assert!(checked.task(global_cleanup).areas.is_empty());

    // Canonical Access equality with Who::person / Who::key.
    let bot = decide_access(&Who::key("billing-bot"));
    assert_eq!(bot, Access::none().allow_in(INVOICING, Action::Start));
    let pay_ops = decide_access(&Who::person("asha@example.com", "sub-1").with_groups(["payments-ops"]));
    assert_eq!(pay_ops, Access::viewer().allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded)));
    let admin = decide_access(&Who::person("admin@example.com", "sub-2"));
    assert_eq!(admin, Access::operator());
    let viewer = Access::viewer();

    // Checked::allows matches engine semantics across operator, viewer, area-scoped, write-only,
    // multi-area, and unscoped tasks.
    assert!(checked.allows(&admin, Action::Start, charge_card));
    assert!(checked.allows(&admin, Action::MarkSucceeded, global_cleanup));

    assert!(!checked.allows(&viewer, Action::Start, charge_card));
    assert!(!checked.allows(&viewer, Action::Start, global_cleanup));

    assert!(checked.allows(&pay_ops, Action::Start, charge_card));
    assert!(checked.allows(&pay_ops, Action::Start, send_invoice), "multi-area task allows via PAYMENTS");
    assert!(!checked.allows(&pay_ops, Action::MarkSucceeded, charge_card));
    assert!(!checked.allows(&pay_ops, Action::Start, reconcile_ledger));
    assert!(!checked.allows(&pay_ops, Action::Start, global_cleanup), "unscoped task requires everywhere");

    assert!(checked.allows(&bot, Action::Start, send_invoice));
    assert!(!checked.allows(&bot, Action::CancelRun, send_invoice));
    assert!(!checked.allows(&bot, Action::Start, charge_card));
    assert!(!checked.allows(&bot, Action::Start, global_cleanup));

    // check output shows task areas and reverse index including unscoped tasks.
    assert!(checked.pipelines.contains("    access areas: payments\n"), "{}", checked.pipelines);
    assert!(checked.pipelines.contains("    access areas: invoicing, payments\n"), "{}", checked.pipelines);
    assert!(
        checked
            .pipelines
            .contains("access areas (static task coverage; access_for decides who acts in each at run time)\n"),
        "{}",
        checked.pipelines
    );
    assert!(checked.pipelines.contains("  finance: reconcile_ledger\n"), "{}", checked.pipelines);
    assert!(checked.pipelines.contains("  invoicing: send_invoice\n"), "{}", checked.pipelines);
    assert!(checked.pipelines.contains("  payments: charge_card, send_invoice\n"), "{}", checked.pipelines);
    assert!(checked.pipelines.contains("  no area (everywhere only): global_cleanup\n"), "{}", checked.pipelines);
}

#[test]
fn check_omits_no_area_line_when_all_tasks_are_scoped() {
    let checked = downbeat::testing::check(scoped_definition(true, false)).expect("valid all-scoped definition");
    assert!(checked.warnings.is_empty(), "{:?}", checked.warnings);
    assert!(checked.pipelines.contains("  payments: charge_card, send_invoice\n"), "{}", checked.pipelines);
    assert!(!checked.pipelines.contains("no area (everywhere only)"), "{}", checked.pipelines);
}

#[test]
fn duplicate_access_for_is_rejected() {
    let def = scoped_definition(true, false).access_for(|_| async { Access::operator() });
    let problems = downbeat::testing::check(def).unwrap_err();
    let text = problems.to_string();
    assert!(text.contains("access_for: access_for is given twice; keep one"), "{text}");
}

#[test]
fn areas_without_access_for_fail_check_but_allow_schedules_and_simulator() {
    let problems = downbeat::testing::check(scoped_definition(false, true)).unwrap_err();
    let text = problems.to_string();
    assert!(text.contains("tasks declare access areas, but Definition::access_for is not set"), "{text}");

    // Schedules::of calls Registry::build (not look_ahead), so partial definitions still work.
    let schedules = downbeat::testing::Schedules::of(scoped_definition(false, true))
        .expect("Schedules::of must succeed without access_for");
    let monday = date!("2026-11-23");
    assert_eq!(schedules.on(charge_card, monday).unwrap().len(), 1);

    // Simulator also runs on Registry::build and must keep working without access_for.
    #[cfg(feature = "testing")]
    {
        let start = date!("2026-11-23").to_datetime(time!("08:00"));
        let sim = downbeat::testing::Simulator::of(scoped_definition(false, true), start)
            .expect("Simulator must succeed without access_for");
        let _ = sim;
    }
}

#[test]
fn checked_queues_and_allows_pause_queue_work_and_panic_on_unused_queue() {
    const HEAVY: Queue = Queue::named("heavy");
    const UNUSED: Queue = Queue::named("unused");

    // Declaring a Queue without AccessArea never requires Definition::access_for.
    let queue_only = Definition::new("UTC").pipeline("work", |p| {
        p.task(charge_card).queue(HEAVY);
        p.task(global_cleanup);
    });
    let checked = downbeat::testing::check(queue_only).expect("queues never trigger MISSING_ACCESS_FOR");
    assert_eq!(checked.queues(), &BTreeSet::from([Queue::DEFAULT, HEAVY]));

    let operator = Access::operator();
    let viewer = Access::viewer();
    let queue_viewer = Access::viewer().allow_pause_queue(HEAVY);
    let queue_write_only = Access::none().allow_pause_queue(HEAVY);
    let area_only = Access::viewer().allow_in(PAYMENTS, Actions::ALL);
    let pause_only_global = Access::none().allow_everywhere(Action::Pause);

    assert!(checked.allows_pause_queue(&operator, HEAVY));
    assert!(checked.allows_pause_queue(&operator, Queue::DEFAULT));
    assert!(!checked.allows_pause_queue(&viewer, HEAVY));
    assert!(checked.allows_pause_queue(&queue_viewer, HEAVY));
    assert!(!checked.allows_pause_queue(&queue_viewer, Queue::DEFAULT));
    assert!(checked.allows_pause_queue(&queue_write_only, HEAVY));
    assert!(!checked.allows_pause_queue(&area_only, HEAVY));
    assert!(!checked.allows_pause_queue(&pause_only_global, HEAVY));

    let panic_result = std::panic::catch_unwind(|| checked.allows_pause_queue(&operator, UNUSED));
    let payload = panic_result.expect_err("unused queue must panic");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        message.contains("unused") && message.contains("default") && message.contains("heavy"),
        "expected unused queue panic listing used queues, got: {message:?}"
    );
}

#[test]
fn who_email_helpers_actions_set_ops_and_access_predicates_work() {
    const START_RETRY: Actions = Actions::of(&[Action::Start, Action::Retry]);
    const PAUSES: Actions = Actions::of(&[Action::Pause, Action::Resume]);
    const COMBINED: Actions = START_RETRY.union(PAUSES);
    const WITHOUT_RETRY: Actions = COMBINED.difference(Actions::of(&[Action::Retry]));

    assert!(Actions::NONE.is_empty());
    assert!(!COMBINED.is_empty());
    assert_eq!(WITHOUT_RETRY.iter().collect::<Vec<_>>(), vec![Action::Start, Action::Pause, Action::Resume]);

    let mixed_case = Who::person("Admin@Example.COM", "sub-1");
    assert!(mixed_case.has_email("admin@example.com"));
    assert!(mixed_case.has_email("ADMIN@EXAMPLE.COM"));
    assert!(!mixed_case.has_email("other@example.com"));
    assert_eq!(mixed_case.email_domain(), Some("Example.COM"));

    assert_eq!(Who::person("no-at-sign", "sub-2").email_domain(), None);
    assert_eq!(Who::person("@example.com", "sub-3").email_domain(), None);
    assert_eq!(Who::person("user@", "sub-4").email_domain(), None);

    let key = Who::key("billing-bot");
    assert!(!key.has_email("billing-bot"));
    assert_eq!(key.email_domain(), None);

    assert!(Access::none().is_none());
    assert!(!Access::none().can_view());
    assert!(Access::viewer().can_view());
    assert!(!Access::viewer().is_none());
    assert!(Access::operator().can_view());
    assert!(!Access::operator().is_none());

    let write_area = Access::none().allow_in(INVOICING, Action::Start);
    assert!(!write_area.can_view());
    assert!(!write_area.is_none());

    let write_queue = Access::none().allow_pause_queue(Queue::named("heavy"));
    assert!(!write_queue.can_view());
    assert!(!write_queue.is_none());
}
