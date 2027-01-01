//! Retrying from the overview: one run in its row, and several at once.

use super::*;

#[tokio::test]
async fn retry_asks_in_the_row_and_changes_nothing() {
    let seen = Seen::fresh().await;
    let (run, _) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    seen.ran(Past::new("dated_target", "failed", 1, 1440)).await;
    let before = snapshot(&seen.database).await;
    let ask = seen.overview().await.attribute("[data-test=retry]", "href").unwrap();
    assert_eq!(ask, format!("/?ask={run}"));

    let open = seen.console.page(&ask).await;
    assert_eq!(rows(&open)[0][1], "The feed said no. 1 task waits for it.");
    assert!(open.text("error").is_none(), "the row above says why");
    assert!(open.text("effects").unwrap().starts_with("Run dated_target again"), "{:?}", open.text("effects"));
    assert_eq!(open.text("confirm").as_deref(), Some("Retry today"), "it says which day");
    let also = open.text("also").unwrap();
    assert_eq!(also, format!("This leaves {} not done: each day needs its own run.", day_name(1)));
    assert_eq!(open.text("backfill"), Some(format!("Backfill {} to today…", day_name(1))));
    let backfill = open.attribute("[data-test=backfill]", "href").unwrap();
    let form = seen.console.page(&backfill).await;
    let (first, last) = (utc_today().yesterday().unwrap().to_string(), utc_today().to_string());
    assert_eq!(form.attribute("[name=from]", "value"), Some(first));
    assert_eq!(form.attribute("[name=to]", "value"), Some(last));
    assert_eq!(open.attribute("[data-test=close]", "href").as_deref(), Some("/"));
    let open_at = ask.clone();
    assert_eq!(open.attribute("#overview", "data-live-url"), Some(ask), "a refresh keeps it open");
    assert_eq!(snapshot(&seen.database).await, before);

    let csrf = seen.console.csrf().await;
    let back = seen.console.post(&format!("/overview/runs/{run}/retry"), &[("csrf", &csrf), ("back", "yes")]).await;
    assert_eq!((back.status().as_u16(), back.headers()["location"].to_str().unwrap()), (303, open_at.as_str()));

    // Someone starts the same work in a chain of its own, which the retry itself does not look at.
    seen.rpc.start_task("dated_target", ()).await;
    let meanwhile = seen.console.page(&open_at).await;
    assert!(meanwhile.text("confirm").is_none(), "a second run is not offered");
    assert!(meanwhile.text("refused").unwrap().starts_with("A run is queued already"));

    let gone = seen.console.page(&format!("/?ask={}", Uuid::new_v4())).await;
    assert!(gone.text("ask").is_none() && !rows(&gone).is_empty(), "the list without an open row");
}

#[tokio::test]
async fn the_open_row_shows_what_the_run_wrote_when_that_says_more() {
    let seen = Seen::fresh().await;
    let (run, _) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    let error = async |chain: &[&str]| {
        sqlx::query("UPDATE downbeat.run SET error_chain = $2 WHERE run_id = $1")
            .bind(run)
            .bind(chain)
            .execute(&seen.database.pool)
            .await
            .unwrap();
        seen.console.page(&format!("/?ask={run}")).await.text("error")
    };
    assert_eq!(error(&["the feed said no"]).await, None, "the reason again");
    let more = error(&["the feed said no", "connection refused"]).await;
    assert_eq!(more.as_deref(), Some("the feed said no\nconnection refused"));

    // The row of a task whose schedule cannot start it says that, and not why its last run failed.
    let (blocked, _) = seen.ran(Past::new("dated", "failed", 0, 9)).await;
    seen.blocked("dated").await;
    let open = seen.console.page(&format!("/?ask={blocked}")).await;
    let row = super::super::calendar::texts(&open, "tr.open [data-test=why]");
    assert!(row[0].starts_with("Its schedule cannot start it: "), "{row:?}");
    assert_eq!(open.text("error").as_deref(), Some("Failed: the feed said no."));
}

#[tokio::test]
async fn a_confirmed_retry_runs_and_the_row_follows_it() {
    let seen = Seen::fresh().await;
    let (run, chain) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    let path = format!("/overview/runs/{run}/retry");
    let done = seen.confirm(&path, &[]).await;
    assert_eq!(done.status(), 303);
    let new: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE chain_id = $1 AND finished_at IS NULL")
        .bind(chain)
        .fetch_one(&seen.database.pool)
        .await
        .unwrap();
    assert_eq!(done.headers()["location"].to_str().unwrap(), format!("/#act-{new}"));

    let queued = seen.overview().await;
    assert_eq!(queued.attribute(&format!("#act-{new}"), "href"), Some(format!("/runs/{new}")));
    assert_eq!(queued.text("under-way").as_deref(), Some("queued"));
    assert!(rows(&queued)[0][1].starts_with("Started by you at "), "{:?}", rows(&queued));
    assert_eq!(queued.text("said").as_deref(), Some("1 being retried"));

    let twice = seen.confirm(&path, &[]).await;
    assert_eq!(twice.status(), 409, "confirmed twice, it starts one run");
    let page = scraper::Html::parse_document(&twice.text().await.unwrap());
    let refused = scraper::Selector::parse("#overview:not([data-live-url]) [data-test=refused]").unwrap();
    assert!(page.select(&refused).next().is_some(), "the overview says why, and no refresh takes it away");
    assert_eq!(support::count_unfinished(&seen.database.pool, "dated_target").await, 1);

    support::sql(
        &seen.database,
        "UPDATE downbeat.run SET status = 'succeeded', reason = 'Succeeded.', calls = 1, started_at = now() - interval '72 seconds',
                finished_at = now() WHERE run_id = $1",
        new,
    )
    .await;
    let right = seen.overview().await;
    let why = &rows(&right)[0][1];
    assert!(why.starts_with("Put right by your run at ") && why.ends_with(", in 1m 12s."), "{why}");
    assert!(right.text("heading").unwrap().starts_with("Everything due is done"), "{:?}", right.text("heading"));
}

#[tokio::test]
async fn a_retry_that_failed_too_says_so() {
    let seen = Seen::fresh().await;
    let (_, chain) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    seen.ran(Past { retry: Some((chain, PERSON)), ..Past::new("dated_target", "failed", 0, 2) }).await;
    let why = &rows(&seen.overview().await)[0][1];
    assert!(why.starts_with("Your retry failed too, at ") && why.contains(": The feed said no."), "{why}");
}

#[tokio::test]
async fn many_are_retried_and_a_refused_one_is_named() {
    let seen = Seen::fresh().await;
    let mut failed = Vec::new();
    for task in ["dated_target", "odd_root", "never_ready"] {
        failed.push(seen.ran(Past::new(task, "failed", 0, 9)).await);
    }
    let ask = seen.overview().await.attribute("[data-test=retry-all]", "href").unwrap();
    let open = seen.console.page(&ask).await;
    assert_eq!(open.texts("member").len(), 3);
    let ticked = open.fields("[data-test=members] input[name]");
    assert_eq!(ticked.len(), 3, "each is ticked: {ticked:?}");

    // A person cancelled the chain of one of them meanwhile.
    sqlx::query(
        "UPDATE downbeat.chain SET cancelled_at = now(), cancelled_by = 'asha@example.com' WHERE chain_id = $1",
    )
    .bind(failed[1].1)
    .execute(&seen.database.pool)
    .await
    .unwrap();
    let runs: Vec<Uuid> = failed.iter().map(|(run, _)| *run).chain([failed[0].0]).collect();
    let answer = seen.confirm("/overview/retry", &runs).await;
    assert_eq!(answer.status(), 409);
    let text = answer.text().await.unwrap();
    assert!(text.contains("2 of 3 were retried. Not retried:"), "a run ticked twice is one: {text}");
    assert!(text.contains(&format!("<li><a href=\"/runs/{}\">odd_root</a>: ", failed[1].0)), "by its name: {text}");
    let retried: Vec<(String, String)> =
        sqlx::query_as("SELECT task_name, actor FROM downbeat.audit WHERE action = 'retry' ORDER BY audit_id")
            .fetch_all(&seen.database.pool)
            .await
            .unwrap();
    let person = |task: &str| (task.to_owned(), PERSON.to_owned());
    assert_eq!(retried, [person("dated_target"), person("never_ready")], "each has its own entry");
    let group = seen.overview().await.text("not-done-group").unwrap();
    assert!(group.contains("2 are queued, 1 is left."), "{group}");

    let csrf = seen.console.csrf().await;
    let left = failed[1].0.to_string();
    let none = seen.console.post("/overview/retry", &[("csrf", &csrf), ("confirm", "yes"), ("ask", &left)]).await;
    assert_eq!(none.status(), 400);
    assert!(none.text().await.unwrap().contains("data-test=\"members\""), "the row it is about stays open");
    let many: Vec<Uuid> = (0..51).map(|_| Uuid::new_v4()).collect();
    assert_eq!(seen.confirm("/overview/retry", &many).await.status(), 400, "at most fifty at once");
}

#[tokio::test]
async fn without_a_csrf_token_nothing_runs() {
    let seen = Seen::fresh().await;
    let (run, _) = seen.ran(Past::new("dated_target", "failed", 0, 9)).await;
    let before = snapshot(&seen.database).await;
    for path in [format!("/overview/runs/{run}/retry"), "/overview/retry".to_owned()] {
        let answer = seen.console.post(&path, &[("confirm", "yes"), ("run", &run.to_string())]).await;
        assert_eq!(answer.status(), 403, "{path}");
    }
    assert_eq!(snapshot(&seen.database).await, before);
}
