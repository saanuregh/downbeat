//! `backfill`: an operator previews or starts a backfill from a terminal, through a running server's RPC.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillView, Page, PageRequest};
use support::AppOutput;
use support::rpc::{Rpc, fresh_keyed_rpc};

fn backfill(rpc: &Rpc, args: &[&str]) -> AppOutput {
    let args = [&["backfill", "starts_two_waiters", "--from", "2026-01-05", "--to", "2026-01-06"][..], args].concat();
    support::run_app(&args, &[("DOWNBEAT_SERVER_URL", &rpc.base), ("DOWNBEAT_API_KEY", &rpc.key)])
}

async fn backfills(rpc: &Rpc) -> Vec<BackfillView> {
    let listed: Page<BackfillView> = rpc.call(methods::BackfillsList { task: None, page: PageRequest::new() }).await;
    listed.items
}

#[tokio::test]
async fn an_operator_previews_a_backfill_then_starts_it_with_the_choices_it_needs() {
    let (_database, rpc) = fresh_keyed_rpc().await;
    let preview = backfill(&rpc, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{}{}", preview.stdout, preview.stderr);
    assert!(preview.stdout.contains("first_chained_waiter would be blocked on all 2 dates"), "{}", preview.stdout);
    assert!(backfills(&rpc).await.is_empty(), "a preview starts nothing");

    let choices = ["--run-first", "awaited_by_a_waiter", "--leave-out", "second_chained_waiter", "--only-missing"];
    let started = backfill(&rpc, &choices);
    assert_eq!(started.code, Some(0), "{}{}", started.stdout, started.stderr);
    let made = backfills(&rpc).await.pop().expect("one backfill");
    assert_eq!(
        started.stdout.trim(),
        format!("started backfill {}: Backfilling starts_two_waiters from 2026-01-05 to 2026-01-06.", made.backfill_id)
    );
    assert_eq!(
        (made.run_first, made.leave_out),
        (vec!["awaited_by_a_waiter".into()], vec!["second_chained_waiter".into()])
    );
    assert!(made.only_missing);

    let refused = backfill(&rpc, &["--leave-out", "echo"]);
    assert_eq!(refused.code, Some(1), "{}", refused.stdout);
    assert!(refused.stderr.contains("echo is not a task this backfill would run"), "{}", refused.stderr);
}
