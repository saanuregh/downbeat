//! What the search says of a task beside its name, in the overview's words. The script that shows it is not run here.

use super::*;

/// Makes a finished run one that is running.
pub(super) const RUNS_NOW: &str =
    "UPDATE downbeat.run SET status = 'running', finished_at = NULL, reason = NULL, lease_owner = 'w',
                                                lease_expires_at = now() + interval '1 hour' WHERE run_id = $1";

struct Said {
    state: String,
    why: String,
    facts: String,
    days: String,
}

/// What the search is told of a task.
fn said(answer: &Page, task: &str) -> Said {
    let row = format!("[data-state-of=\"/tasks/{task}\"]");
    let text = |part: &str| super::super::calendar::texts(answer, &format!("{row} {part}")).remove(0);
    let label = answer.attribute(&format!("{row} svg.spark"), "aria-label").unwrap();
    Said {
        state: text(".palette-state"),
        why: text(".said b"),
        facts: text(".said span"),
        days: label.strip_prefix(&format!("{task}, the last 14 days: ")).unwrap().to_owned(),
    }
}

#[tokio::test]
async fn the_search_says_how_each_task_is() {
    let seen = Seen::fresh().await;
    let (failed, _) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    seen.ran(Past::new("dated_target", "failed", 2, 2880)).await;
    for (days, status) in [(1, "failed"), (1, "succeeded"), (0, "succeeded")] {
        seen.ran(Past::new("odd_root", status, days, 5 + days * 1440 - i32::from(status == "succeeded"))).await;
    }
    seen.ran(Past::new("keeps_three", "cancelled", 0, 5).because("Cancelled by asha.")).await;
    seen.ran(Past::new("switched_off", "failed", 0, 5)).await;
    seen.blocked("dated").await;
    seen.rpc.pause_until_resumed(PauseKind::Task, "never_ready", "maintenance").await;

    let answer = seen.console.part("/search").await;
    assert!(answer.title().is_empty(), "only what the search shows");
    let shown = |task: &str| said(&answer, task);
    let missing = shown("dated_target");
    assert_eq!(missing.state, format!("not done {}, today", day_name(2)));
    assert_eq!(missing.why, "The feed said no.");
    assert!(missing.facts.starts_with("Failed ") && missing.facts.contains(" · each needs its own run"));
    assert!(missing.facts.ends_with(" · 1 task waits for it"), "{}", missing.facts);
    assert_eq!(missing.days, "2 not done");

    let done = shown("odd_root");
    assert!(done.state.starts_with("done "), "{}", done.state);
    assert_eq!(done.why, format!("Done for every day since {}.", day_name(1)));
    assert!(done.facts.starts_with("1 of 14 days had trouble · "), "{}", done.facts);

    assert_eq!(
        (shown("keeps_three").state.as_str(), shown("keeps_three").why.as_str()),
        ("cancelled today", "Cancelled by asha.")
    );
    assert_eq!(shown("switched_off").state, "off", "whatever its last run did");
    assert!(shown("dated").state.starts_with("cannot start since "), "{}", shown("dated").state);
    assert!(shown("never_ready").state.starts_with("paused since "));
    assert!(shown("never_ready").why.ends_with(": maintenance"), "{}", shown("never_ready").why);
    assert_eq!((shown("echo").state.as_str(), shown("echo").facts.as_str()), ("never ran", "On demand"));

    seen.confirm(&format!("/overview/runs/{failed}/retry"), &[]).await;
    let retried = said(&seen.console.part("/search").await, "dated_target");
    assert!(retried.state.starts_with("queued since "), "{}", retried.state);
    assert!(retried.why.starts_with("Started by you at "), "{}", retried.why);
}

#[tokio::test]
async fn a_task_that_runs_only_after_one_that_is_not_done_waits_for_it() {
    let seen = Seen::fresh().await;
    let state = async |task: &str| said(&seen.console.part("/search").await, task).state;
    seen.ran(Past::new("dated_after_undated", "succeeded", 1, 1440)).await;
    seen.ran(Past::new("undated_parent", "failed", 0, 9)).await;
    assert_eq!(state("dated_after_undated").await, "waiting for undated_parent");
    let page = async || seen.console.page("/tasks/dated_after_undated").await;
    assert_eq!(
        page().await.text("waiting").as_deref(),
        Some("waiting It runs only after undated_parent, which is not done."),
        "its own page says so too"
    );
    assert!(page().await.text("done").is_none(), "the day it waits for is not");

    // One that runs is not waiting.
    let (now, _) = seen.ran(Past::new("dated_after_undated", "succeeded", 0, 1)).await;
    support::sql(&seen.database, RUNS_NOW, now).await;
    assert_eq!(state("dated_after_undated").await, "running for today");
    assert!(page().await.text("waiting").is_none());
    support::sql(&seen.database, "DELETE FROM downbeat.run WHERE run_id = $1", now).await;

    // One that did the day before the other failed waits for nothing.
    let (today, _) = seen.ran(Past::new("dated_after_undated", "succeeded", 0, 20)).await;
    assert!(state("dated_after_undated").await.starts_with("done "));
    assert!(page().await.text("waiting").is_none());
    support::sql(&seen.database, "DELETE FROM downbeat.run WHERE run_id = $1", today).await;

    // Nor one whose parent works again, though a day of it is missing.
    seen.ran(Past::new("dated_target", "failed", 1, 1440)).await;
    assert!(state("needs_one_and_waits_for_another").await.starts_with("waiting for dated_target"));
    seen.ran(Past::new("dated_target", "succeeded", 0, 5)).await;
    assert_eq!(state("needs_one_and_waits_for_another").await, "never ran");
}

/// A day from before those looked back on is known when it is that of the task's latest run.
#[tokio::test]
async fn a_task_that_did_its_part_of_an_old_day_does_not_wait_for_it() {
    let seen = Seen::fresh().await;
    seen.ran(Past::new("undated_parent", "failed", 20, 20 * 1440)).await;
    let state = async || said(&seen.console.part("/search").await, "dated_after_undated");
    assert_eq!(state().await.state, "waiting for undated_parent");
    seen.ran(Past::new("dated_after_undated", "succeeded", 20, 20 * 1440 - 5)).await;
    let done = state().await;
    assert!(done.state.starts_with("done "), "{}", done.state);
    assert_eq!(done.why, "No run for any of the last 14 days.");
    assert!(seen.console.page("/tasks/dated_after_undated").await.text("waiting").is_none());
}

#[tokio::test]
async fn a_run_for_a_day_long_past_is_said_to_be_running() {
    let seen = Seen::fresh().await;
    seen.ran(Past::new("dated_target", "succeeded", 0, 5)).await;
    let (run, _) = seen.ran(Past::new("dated_target", "succeeded", 20, 1)).await;
    support::sql(&seen.database, RUNS_NOW, run).await;
    let day = utc_today().saturating_sub(jiff::Span::new().days(20));
    let said = said(&seen.console.part("/search").await, "dated_target");
    assert_eq!((said.state, said.why), (format!("running for {day}"), format!("A run for {day} is under way.")));
    assert!(said.facts.starts_with("Last done "), "{}", said.facts);
}

/// Without the script, or when the address is copied, the list of tasks says the same.
#[tokio::test]
async fn opened_by_its_address_the_search_leads_to_the_tasks() {
    let seen = Seen::fresh().await;
    let page = seen.console.get("/search").await;
    assert_eq!((page.status, page.headers["location"].to_str().unwrap()), (303, "/tasks"));
}
