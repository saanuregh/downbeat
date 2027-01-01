//! What the overview says of a task, said the same way in the list of tasks and on the task's own page.

use super::*;

/// The days of a task as its small chart says them to who cannot see it, on the page at `path`.
fn strip(page: &Page, task: &str) -> Option<String> {
    let label = page.attribute(&format!("svg.spark[aria-label^=\"{task},\"]"), "aria-label")?;
    Some(label.strip_prefix(&format!("{task}, ")).unwrap().to_owned())
}

#[tokio::test]
async fn a_task_says_which_days_are_not_done() {
    let seen = Seen::fresh().await;
    let page = async || seen.console.page("/tasks/dated_target").await;
    assert!(page().await.text("history").is_none(), "it never ran");
    assert!(page().await.text("done").is_none());

    let (old, _) = seen.ran(Past::new("dated_target", "failed", 20, 20 * 1440)).await;
    seen.ran(Past::new("dated_target", "succeeded", 1, 1440)).await;
    let long_ago = page().await;
    let day = utc_today().saturating_sub(jiff::Span::new().days(20));
    assert_eq!(
        long_ago.text("not-done"),
        Some(format!("not done {day}. The feed said no. 1 task waits for it. Later days are done."))
    );
    assert!(long_ago.text("last-run").is_none(), "one line says how it stands");
    assert!(long_ago.text("facts").unwrap().contains("last run "), "{:?}", long_ago.text("facts"));
    let retry = long_ago.attribute("[data-test=retry]", "href");
    assert_eq!(retry, Some(format!("/runs/{old}")), "the overview does not look back so far");

    seen.ran(Past::new("dated_target", "failed", 2, 2880)).await;
    let (run, _) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    let failing = page().await;
    let says = failing.text("not-done").unwrap();
    assert!(says.starts_with(&format!("not done 3 days since {day}. The feed said no.")), "{says}");
    assert!(failing.text("last-run").is_none());
    let retry = failing.attribute("[data-test=retry]", "href").unwrap();
    assert_eq!(retry, format!("/?ask={run}"));
    assert!(seen.console.page(&retry).await.text("ask").is_some(), "its row is open there");
    assert_eq!(
        (failing.text("days-done"), failing.text("days-lost")),
        (Some("1 day done".into()), Some("3 not done".into()))
    );
    let bars = failing.html.select(&scraper::Selector::parse(".history [data-bars] > a").unwrap()).count();
    assert_eq!(bars, 30);

    seen.confirm(&format!("/overview/runs/{run}/retry"), &[]).await;
    let queued = page().await;
    assert!(queued.text("not-done").unwrap().contains("Started by you at "), "{:?}", queued.text("not-done"));
    assert_eq!(queued.text("last-run").as_deref(), Some("failed The feed said no."), "why is still said meanwhile");
    assert!(queued.attribute("[data-test=retry]", "href").is_none(), "it is being retried");
}

#[tokio::test]
async fn a_task_whose_every_day_is_done_says_since_when_and_what_trouble_it_has() {
    let seen = Seen::fresh().await;
    for days in 0..4 {
        let ran = Past::new("odd_root", "succeeded", days, 5 + days * 1440).because("Succeeded.");
        seen.ran(Past { failures: i32::from(days > 0), ..ran }).await;
    }
    let page = seen.console.page("/tasks/odd_root").await;
    let done = page.text("done").unwrap();
    assert_eq!(done, format!("done For every day since {}.", day_name(3)));
    assert!(page.text("last-run").is_none(), "a run that succeeded needs no line");
    let trouble = page.text("trouble").unwrap();
    assert_eq!(trouble, "works only after a retry Needed a retry on 3 of 4 days. A try failed on 3 of 4 runs.");
    assert_eq!(page.text("days-troubled").as_deref(), Some("3 of them with trouble"));

    // The overview lists a day from before those it looks back on when its run failed on one of them, and then
    // leaves the task out of "Worth improving".
    seen.ran(Past::new("odd_root", "failed", 20, 20 * 1440)).await;
    assert!(seen.console.page("/tasks/odd_root").await.text("trouble").is_some());
    seen.ran(Past::new("odd_root", "failed", 20, 1440)).await;
    assert!(seen.console.page("/tasks/odd_root").await.text("trouble").is_none());
}

#[tokio::test]
async fn a_last_run_with_more_to_say_has_a_line_of_its_own() {
    let seen = Seen::fresh().await;
    let warned = "Succeeded with a warning: an old file.";
    seen.ran(Past::new("odd_root", "succeeded", 0, 5).because(warned)).await;
    let page = seen.console.page("/tasks/odd_root").await;
    assert_eq!(page.text("done").as_deref(), Some("done For today."));
    assert_eq!(page.text("last-run").as_deref(), Some("succeeded With a warning: an old file."));
    assert_eq!(super::super::calendar::texts(&page, "[data-test=runs-table] th").last().unwrap(), "Run");
    let reason = |page: &Page| page.html.html().contains("<th>Reason</th>");
    assert!(reason(&page), "one of its runs has a reason");
    for ended in 10..30 {
        seen.ran(Past::new("keeps_three", "succeeded", 0, ended).because("Succeeded.")).await;
    }
    let page = seen.console.page("/tasks/keeps_three").await;
    assert_eq!(page.texts("run-row").len(), 6, "a link leads to the rest");
    assert!(!reason(&page) && page.text("last-run").is_none());

    // No day looked back on is done, so nothing else says how it stands.
    seen.ran(Past::new("never_ready", "succeeded", 40, 5)).await;
    let page = seen.console.page("/tasks/never_ready").await;
    assert_eq!((page.text("done"), page.text("last-run").as_deref()), (None, Some("succeeded")));
}

#[tokio::test]
async fn a_task_that_cannot_start_is_not_also_worth_improving() {
    let seen = Seen::fresh().await;
    for days in 0..4 {
        seen.ran(Past { failures: 1, ..Past::new("dated", "succeeded", days, 5 + days * 1440) }).await;
    }
    let trouble = async || seen.console.page("/tasks/dated").await.text("trouble");
    assert!(trouble().await.is_some());
    seen.ran(Past::new("dated", "failed", 20, 20 * 1440)).await;
    assert!(trouble().await.is_some(), "the overview does not look back so far");
    seen.blocked("dated").await;
    assert!(trouble().await.is_none());
}

#[tokio::test]
async fn a_task_that_is_held_up_overdue_or_cancelled_is_not_called_done() {
    let seen = Seen::fresh().await;
    let page = async |task: &str| seen.console.page(&format!("/tasks/{task}")).await;
    // Only the newest day matters for it, so nothing is missing; yet nobody did the day that was cancelled.
    seen.ran(Past::new("keeps_three", "succeeded", 3, 3 * 1440)).await;
    seen.ran(Past::new("keeps_three", "cancelled", 2, 2880)).await;
    seen.ran(Past::new("keeps_three", "succeeded", 1, 1440)).await;
    let since = page("keeps_three").await.text("done").unwrap();
    assert!(since.starts_with(&format!("done For every day since {}.", day_name(1))), "{since}");
    seen.ran(Past::new("odd_root", "cancelled", 0, 5).because("Cancelled by asha.")).await;
    let cancelled = page("odd_root").await;
    assert_eq!(cancelled.text("not-done").as_deref(), Some("cancelled Today. Cancelled by asha. Not counted."));
    assert!(cancelled.text("done").is_none());

    seen.ran(Past::new("expected_often", "succeeded", 0, 60)).await;
    let overdue = page("expected_often").await;
    assert!(overdue.text("overdue").is_some() && overdue.text("done").is_none(), "{:?}", overdue.text("done"));
    seen.blocked("dated").await;
    let blocked = page("dated").await.text("not-done").unwrap();
    assert!(blocked.starts_with("cannot start Its schedule cannot start it: the rule failed."), "{blocked}");

    seen.ran(Past::new("switched_off", "succeeded", 1, 1440)).await;
    seen.ran(Past::new("switched_off", "failed", 0, 5)).await;
    let off = page("switched_off").await;
    assert!(off.text("done").is_none() && off.text("not-done").is_none() && off.text("off").is_some());
    assert_eq!(off.text("days-lost").as_deref(), Some("1 not done"));
}

#[tokio::test]
async fn a_start_no_server_made_is_started_from_the_tasks_page() {
    let seen = Seen::fresh().await;
    let yesterday = utc_today().yesterday().unwrap();
    let due = support::utc_at(yesterday, jiff::civil::time(9, 0, 0, 0));
    seen.dropped("report", due, due).await;
    let page = seen.console.page("/tasks/report").await;
    let says = page.text("not-done").unwrap();
    assert!(says.starts_with(&format!("not done {}. No server started it at ", day_name(1))), "{says}");
    let start = page.attribute("[data-test=start]", "href");
    assert_eq!(start, Some(format!("/tasks/report/start?for_date={yesterday}&schedule=report")));

    seen.rpc.start_task("report", ()).await;
    support::sql(&seen.database, "UPDATE downbeat.run SET for_date = for_date - 1 WHERE $1 IS NOT NULL", Uuid::nil())
        .await;
    let started = seen.console.page("/tasks/report").await;
    let start = started.attribute("[data-test=start]", "href");
    assert_eq!(start.as_deref(), Some("/tasks/report/start"), "that day is not offered a second time");
}

#[tokio::test]
async fn the_list_of_tasks_shows_each_ones_days_and_is_narrowed_by_how_it_stands() {
    let seen = Seen::fresh().await;
    seen.ran(Past::new("dated_target", "failed", 1, 1440)).await;
    seen.ran(Past::new("dated_target", "succeeded", 0, 5)).await;
    for (days, status) in [(1, "failed"), (1, "succeeded"), (0, "succeeded")] {
        seen.ran(Past::new("odd_root", status, days, 5 + days * 1440 - i32::from(status == "succeeded"))).await;
    }
    seen.ran(Past::new("switched_off", "failed", 0, 5)).await;
    for ended in 1..=5 {
        seen.ran(Past::new("undated_parent", "succeeded", 0, ended)).await;
    }
    seen.rpc.pause_until_resumed(PauseKind::Task, "never_ready", "maintenance").await;

    let all = seen.console.page("/tasks").await;
    let days = |task: &str| strip(&all, task);
    assert_eq!(days("dated_target").as_deref(), Some("the last 14 days: 1 not done, 1 done"));
    assert_eq!(days("odd_root").as_deref(), Some("the last 14 days: 1 with trouble, 1 done"));
    assert_eq!(days("echo"), None, "it has no runs");
    assert_eq!(strip(&seen.overview().await, "dated_target"), days("dated_target"), "as the overview has it");
    let usual = |task: &str| super::super::calendar::texts(&all, &format!("tr:has(#task-{task}) [data-test=usual]"));
    assert_eq!((usual("undated_parent"), usual("echo")), (vec!["1m 0s".to_owned()], vec![String::new()]));
    assert_eq!(days("switched_off").as_deref(), Some("the last 14 days: 1 not done"), "nobody put it right");

    let cell = |page: &Page, task: &str, part: &str| {
        super::super::calendar::texts(page, &format!("tr:has(#task-{task}) {part}")).join(" ")
    };
    let state = |task: &str| cell(&all, task, "[data-test=state]");
    assert_eq!(state("dated_target"), format!("not done {}", day_name(1)), "though its last run succeeded");
    assert!(state("odd_root").starts_with("done today "), "{}", state("odd_root"));
    assert_eq!((state("switched_off"), state("echo")), ("off".to_owned(), "never ran".to_owned()));
    assert!(state("never_ready").starts_with("paused since "), "{}", state("never_ready"));
    assert_eq!(cell(&all, "dated_target", ".summary"), "The feed said no.", "why, beside its name");
    assert_eq!(cell(&all, "on_its_own_queue", ".tag"), "queue quick");
    assert_eq!(cell(&all, "echo", ".tag"), "", "the usual queue goes without saying");

    for (state, tasks) in [("not_done", "dated_target"), ("had_trouble", "odd_root"), ("paused", "never_ready")] {
        let page = seen.console.page(&format!("/tasks?state={state}")).await;
        assert_eq!(page.texts("task-name"), [tasks], "{state}");
        assert_eq!(page.attribute("#filter-state [selected]", "value").as_deref(), Some(state));
    }
    let none = seen.console.page("/tasks?state=paused&find=echo").await;
    assert!(none.texts("task-name").is_empty() && none.text("tasks").unwrap().starts_with("No tasks match."));
    assert_eq!(seen.console.get("/tasks?state=fine").await.status, 400);

    // A list cut down to one task still says that it waits for another.
    seen.ran(Past::new("undated_parent", "failed", 0, 0)).await;
    let alone = seen.console.page("/tasks?find=dated_after_undated").await;
    assert_eq!(cell(&alone, "dated_after_undated", "[data-test=state]"), "waiting for undated_parent");
}
