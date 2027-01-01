//! Access control tests for the market example: static area and queue coverage from
//! `testing::check` and caller policy decisions from `access::resolve`.

use std::collections::BTreeSet;

use downbeat::access::{Access, Action, Actions, Who};
use downbeat::prelude::Queue;

use crate::{Deployment, HEAVY, access, accounts, definition_for, fetch_prices};

#[test]
fn deployments_declare_expected_access_areas_and_queues() {
    for deployment in [Deployment::Production, Deployment::Dev] {
        let checked = downbeat::testing::check(definition_for(deployment)).unwrap();
        assert!(checked.warnings.is_empty(), "{deployment:?}: {:#?}", checked.warnings);
        assert_eq!(checked.areas(), &BTreeSet::from(access::AREAS));
        assert_eq!(checked.queues(), &BTreeSet::from([Queue::DEFAULT, HEAVY]));

        assert_eq!(checked.task(fetch_prices).areas, vec![access::MARKET_DATA]);
        assert_eq!(checked.task("send_statement").areas, vec![access::ACCOUNTS, access::STATEMENTS]);
        assert_eq!(checked.task("daily_report").areas, vec![access::REPORTING]);
        assert!(checked.task("housekeeping").areas.is_empty(), "upkeep is intentionally unscoped");

        assert!(
            checked.pipelines.contains("access areas (static task coverage"),
            "{deployment:?}:\n{}",
            checked.pipelines
        );
        assert!(
            checked.pipelines.contains("no area (everywhere only): housekeeping"),
            "{deployment:?}:\n{}",
            checked.pipelines
        );
    }
}

#[tokio::test]
async fn access_policy_enforces_roles_areas_queues_and_write_only_key() {
    let checked = downbeat::testing::check(definition_for(Deployment::Production)).unwrap();

    // market-ops: full operator across all areas, unscoped tasks, and queues.
    let ops = access::resolve(Who::person("ops@example.com", "sub-ops").with_groups(["market-ops"])).await;
    assert_eq!(ops, Access::operator());
    assert!(checked.allows(&ops, Action::Start, "housekeeping"));
    assert!(checked.allows(&ops, Action::MarkSucceeded, fetch_prices));
    assert!(checked.allows_pause_queue(&ops, HEAVY));
    assert!(checked.allows_pause_queue(&ops, Queue::DEFAULT));

    // trading-desk: viewer everywhere, market_data actions except MarkSucceeded, plus HEAVY queue pause.
    let trader = access::resolve(Who::person("trader@example.com", "sub-trader").with_groups(["trading-desk"])).await;
    assert!(trader.can_view());
    assert_eq!(
        trader,
        Access::viewer()
            .allow_in(access::MARKET_DATA, Actions::ALL.without(Action::MarkSucceeded))
            .allow_pause_queue(HEAVY)
    );
    assert!(checked.allows(&trader, Action::Start, fetch_prices));
    assert!(checked.allows(&trader, Action::Retry, fetch_prices));
    assert!(!checked.allows(&trader, Action::MarkSucceeded, fetch_prices));
    assert!(!checked.allows(&trader, Action::Start, "daily_report"));
    assert!(!checked.allows(&trader, Action::Start, "housekeeping"));
    assert!(checked.allows_pause_queue(&trader, HEAVY));
    assert!(!checked.allows_pause_queue(&trader, Queue::DEFAULT));

    // statement-portal: write-only RPC key that can only start statement tasks.
    let portal = access::resolve(Who::key("statement-portal")).await;
    assert!(!portal.can_view());
    assert!(!portal.is_none());
    assert_eq!(portal, Access::none().allow_in(access::STATEMENTS, Action::Start));
    assert!(checked.allows(&portal, Action::Start, "send_statement"));
    assert!(!checked.allows(&portal, Action::CancelRun, "send_statement"));
    assert!(!checked.allows(&portal, Action::Start, accounts::sync_account));
    assert!(!checked.allows(&portal, Action::Start, fetch_prices));
    assert!(!checked.allows_pause_queue(&portal, HEAVY));

    // auditors: read-only viewer everywhere.
    let auditor = access::resolve(Who::person("auditor@example.com", "sub-auditor").with_groups(["auditors"])).await;
    assert_eq!(auditor, Access::viewer());
    assert!(!checked.allows(&auditor, Action::Start, fetch_prices));
    assert!(!checked.allows(&auditor, Action::Start, "housekeeping"));
    assert!(!checked.allows_pause_queue(&auditor, HEAVY));
    assert!(!checked.allows_pause_queue(&auditor, Queue::DEFAULT));

    // Unknown callers fail closed.
    let unknown_person = access::resolve(Who::person("stranger@example.com", "sub-unknown")).await;
    assert!(unknown_person.is_none());
    assert_eq!(unknown_person, Access::none());
    let unknown_key = access::resolve(Who::key("other-service")).await;
    assert!(unknown_key.is_none());
    assert_eq!(unknown_key, Access::none());
}
