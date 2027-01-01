//! Tier 1 console roles (`DOWNBEAT_ROLE_VIEWER`, `DOWNBEAT_ROLE_OPERATOR`): exhaustive route gates
//! for viewers (4 GET action forms and all 17 POST routes across bare/back/preview/confirm), Case A
//! 15-email multiline lists, Case C nested-claim group roles + filtered session cookies, and
//! mid-session revocation clearing cookies cleanly.

use downbeat_e2e::ScheduleGroup;
use serde_json::json;
use uuid::Uuid;

use super::calendar::texts;
use crate::fake_provider::{SESSION, setup, sign_in, start_with};
use crate::support::console::{Console, open, set_cookies};
use crate::support::{App, Database, Ended, ended_yesterday, free_port, wait_until_up};

async fn audit_count(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

async fn seed_queued_run(database: &Database, pipeline: &str, task: &str) -> (Uuid, Uuid) {
    let chain_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, $2, $3)")
        .bind(chain_id)
        .bind(pipeline)
        .bind(task)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, for_date)
         VALUES ($1, $2, 'default', 0, now() + interval '1 hour', 'person', $3, '{\"text\":\"seed\"}'::jsonb,
                 md5($1::text), $2 || '@' || CURRENT_DATE || ':' || md5($1::text), 'queued', 'Waiting.', CURRENT_DATE)",
    )
    .bind(run_id)
    .bind(task)
    .bind(chain_id)
    .execute(&database.pool)
    .await
    .unwrap();
    (chain_id, run_id)
}

async fn assert_post_variants_forbidden(viewer: &Console, csrf: &str, path: &str, preview_fields: &[(&str, &str)]) {
    let variants: &[(&str, Vec<(&str, &str)>)] = &[
        ("bare", vec![("csrf", csrf)]),
        ("back", vec![("csrf", csrf), ("back", "yes")]),
        ("preview", preview_fields.iter().copied().chain([("csrf", csrf)]).collect()),
        ("confirm", preview_fields.iter().copied().chain([("csrf", csrf), ("confirm", "yes")]).collect()),
    ];
    for (variant, fields) in variants {
        let response = viewer.post(path, fields).await;
        let status = response.status().as_u16();
        let body = response.text().await.unwrap();
        assert_eq!(status, 403, "POST {path} ({variant}) must be 403, body:\n{body}");
        assert!(body.contains("Not allowed"), "POST {path} ({variant}) must show 'Not allowed':\n{body}");
    }
}

#[tokio::test]
async fn viewer_reads_pages_is_forbidden_on_all_action_routes_and_can_sign_out() {
    let database = Database::fresh().await;
    let (provider, console) = setup(
        &database,
        &[("DOWNBEAT_ROLE_VIEWER", "viewer@example.com"), ("DOWNBEAT_ROLE_OPERATOR", "op@example.com")],
    )
    .await;

    // Seed real fixtures: queued/waiting run + chain, failed run, pause, override, backfill.
    let (chain_id, queued_run) = seed_queued_run(&database, "basics", "echo").await;
    let failed_run = ended_yesterday(&database.pool, Ended::new("panics", "failed")).await;

    // Create a pause as op@example.com through the real console.
    provider.next("op@example.com");
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op = Console::with_cookie(&console.base, &op_cookie);
    op.act("/pauses/task/echo", &[("note", "seeded pause"), ("until_resumed", "true")]).await;

    let override_id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ('report', '2030-01-07', 'seeded override', 'op@example.com') RETURNING override_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let backfill_id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('dated', '2030-01-07', '2030-01-08', '2030-01-07', 'op@example.com') RETURNING backfill_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    // Sign in as viewer@example.com.
    provider.next("viewer@example.com");
    let viewer_cookie = sign_in(&console.base).await.unwrap();
    let viewer = Console::with_cookie(&console.base, &viewer_cookie);

    // Viewer can read all console pages with 200.
    let chain_path = format!("/chains/{chain_id}");
    for read_path in ["/", "/tasks", "/tasks/echo", "/runs", chain_path.as_str(), "/queues", "/calendar", "/audit"] {
        viewer.page(read_path).await;
    }

    let csrf = viewer.csrf().await;
    let audit_before = audit_count(&database).await;

    // All 4 GET action-form routes return 403 Forbidden with "Not allowed".
    let mark_path = format!("/runs/{failed_run}/mark-succeeded");
    for get_action in ["/tasks/echo/start", "/tasks/dated/backfill", "/pauses/task/echo", mark_path.as_str()] {
        let page = viewer.get(get_action).await;
        assert_eq!(page.status, 403, "GET {get_action} must be 403");
        let html = page.html.html();
        assert!(html.contains("Not allowed"), "GET {get_action} must show 'Not allowed': {html}");
    }

    // All 17 POST routes return 403 Forbidden with "Not allowed" across bare, back=yes, preview,
    // and confirm=yes (with valid CSRF so we prove RBAC 403, not CSRF 403).
    let backfill_cancel = format!("/tasks/dated/backfills/{backfill_id}/cancel");
    let chain_cancel = format!("/chains/{chain_id}/cancel");
    let run_cancel = format!("/runs/{queued_run}/cancel");
    let run_check = format!("/runs/{queued_run}/check-now");
    let run_retry = format!("/runs/{failed_run}/retry");
    let run_restart = format!("/runs/{failed_run}/restart");
    let override_remove = format!("/calendar/overrides/{override_id}/remove");
    let calendar_retry = format!("/calendar/runs/{failed_run}/retry");
    let overview_retry = format!("/overview/runs/{failed_run}/retry");
    let failed_run = failed_run.to_string();

    let post_routes: &[(&str, &[(&str, &str)])] = &[
        ("/tasks/echo/start", &[("f_text", "hi")]),
        ("/tasks/report/schedules/report/run-now", &[]),
        ("/tasks/dated/backfill", &[("from", "2030-01-07"), ("to", "2030-01-08"), ("dates", "missing")]),
        (backfill_cancel.as_str(), &[]),
        ("/pauses/task/echo", &[("note", "try"), ("until_resumed", "true")]),
        ("/pauses/task/echo/resume", &[]),
        (chain_cancel.as_str(), &[]),
        (run_cancel.as_str(), &[]),
        (run_check.as_str(), &[]),
        (run_retry.as_str(), &[]),
        (run_restart.as_str(), &[]),
        (mark_path.as_str(), &[("note", "try")]),
        ("/calendar/overrides", &[("date", "2030-01-08"), ("schedule", "report"), ("note", "try")]),
        (override_remove.as_str(), &[("date", "2030-01-07")]),
        (calendar_retry.as_str(), &[("date", "2030-01-07")]),
        (overview_retry.as_str(), &[]),
        ("/overview/retry", &[("run", failed_run.as_str())]),
    ];

    for &(path, preview_fields) in post_routes {
        assert_post_variants_forbidden(&viewer, &csrf, path, preview_fields).await;
    }

    // Explicit check: POST /calendar/overrides with missing date also returns 403 (not 422/400).
    let missing_date = viewer.post("/calendar/overrides", &[("csrf", &csrf), ("schedule", "report")]).await;
    assert_eq!(missing_date.status(), 403);
    let missing_date_body = missing_date.text().await.unwrap();
    assert!(missing_date_body.contains("Not allowed"), "{missing_date_body}");

    // Zero audit rows written during all viewer attempts.
    assert_eq!(audit_count(&database).await, audit_before, "viewer refusals must leave downbeat.audit unchanged");

    // Viewer can still POST /auth/sign-out cleanly.
    let sign_out = viewer.post("/auth/sign-out", &[("csrf", &csrf)]).await;
    assert_eq!(sign_out.status(), 303);
    assert_eq!(sign_out.headers()["location"], "/auth/signed-out");
    let [cleared] = set_cookies(&sign_out, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");
}

#[tokio::test]
async fn case_a_fifteen_email_multiline_roles() {
    let database = Database::fresh().await;
    let viewers = "\n\
        v1@example.com, v2@example.com,\n\
        v3@example.com\n\
        v4@example.com, v5@example.com\n\
        v6@example.com\n\
        v7@example.com, v8@example.com\n\
        v9@example.com\n\
        v10@example.com\n";
    let operators = "\
        op1@example.com,\n\
        op2@example.com, op3@example.com\n\
        op4@example.com\n\
        op5@example.com\n";
    let (provider, console) =
        setup(&database, &[("DOWNBEAT_ROLE_VIEWER", viewers), ("DOWNBEAT_ROLE_OPERATOR", operators)]).await;

    // Listed viewer signs in (200) and cannot mutate.
    provider.next("V7@EXAMPLE.COM");
    let viewer_cookie = sign_in(&console.base).await.unwrap();
    let viewer = Console::with_cookie(&console.base, &viewer_cookie);
    viewer.page("/runs").await;
    assert_eq!(viewer.get("/tasks/echo/start").await.status, 403);

    // Listed operator signs in and mutates (303 redirect on confirmed pause).
    provider.next("OP3@Example.com");
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op = Console::with_cookie(&console.base, &op_cookie);
    let csrf = op.csrf().await;
    let pause = op
        .post(
            "/pauses/task/echo",
            &[("csrf", &csrf), ("note", "case a op"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(pause.status(), 303);

    // Unlisted email is refused at /auth/callback with 403 and NO Set-Cookie (checked by sign_in).
    provider.next("stranger@example.com");
    assert_eq!(sign_in(&console.base).await, Err(403));
}

#[tokio::test]
async fn case_c_nested_claim_group_roles_filter_cookie_groups() {
    let database = Database::fresh().await;
    let (provider, console) = setup(
        &database,
        &[
            ("DOWNBEAT_GROUPS_CLAIM", "/realm_access/roles"),
            ("DOWNBEAT_ROLE_VIEWER", "group:downbeat-viewers"),
            ("DOWNBEAT_ROLE_OPERATOR", "group:downbeat-ops"),
        ],
    )
    .await;

    // User in downbeat-viewers (+ unrelated IdP groups) gets viewer (403 on writes) and cookie
    // stores ONLY referenced groups.
    provider.next("alice@example.com");
    provider.set_claim(
        "realm_access",
        json!({ "roles": ["everyone", "downbeat-viewers", "billing-noise", "downbeat-viewers"] }),
    );
    let viewer_cookie = sign_in(&console.base).await.unwrap();
    let session = open(&console.cookie_key, &viewer_cookie).expect("valid session cookie");
    assert_eq!(session["groups"], json!(["downbeat-viewers"]), "only referenced groups kept: {session}");
    assert_eq!(session["subject"], json!("subject-alice@example.com"));

    let viewer = Console::with_cookie(&console.base, &viewer_cookie);
    viewer.page("/tasks").await;
    let csrf = viewer.csrf().await;
    let denied = viewer
        .post("/pauses/task/echo", &[("csrf", &csrf), ("note", "no"), ("until_resumed", "true"), ("confirm", "yes")])
        .await;
    assert_eq!(denied.status(), 403);

    // User in downbeat-ops mutates (303).
    provider.next("bob@example.com");
    provider.set_claim("realm_access", json!({ "roles": ["downbeat-ops", "unrelated"] }));
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op_session = open(&console.cookie_key, &op_cookie).expect("valid session cookie");
    assert_eq!(op_session["groups"], json!(["downbeat-ops"]), "{op_session}");
    let op = Console::with_cookie(&console.base, &op_cookie);
    let csrf = op.csrf().await;
    let pause = op
        .post(
            "/pauses/task/echo",
            &[("csrf", &csrf), ("note", "case c op"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(pause.status(), 303);

    // User in neither group is refused at /auth/callback with 403 and NO session cookie.
    provider.next("charlie@example.com");
    provider.set_claim("realm_access", json!({ "roles": ["unrelated"] }));
    assert_eq!(sign_in(&console.base).await, Err(403));
}

#[tokio::test]
async fn mid_session_role_revocation_clears_cookie_without_redirect_loop() {
    let database = Database::fresh().await;
    let (provider, console) = setup(
        &database,
        &[("DOWNBEAT_ROLE_VIEWER", "viewer@example.com"), ("DOWNBEAT_ROLE_OPERATOR", "op@example.com")],
    )
    .await;

    provider.next("viewer@example.com");
    let viewer_cookie = sign_in(&console.base).await.unwrap();
    let cookie_key = console.cookie_key.clone();
    drop(console);

    // Restart with the same cookie key, removing viewer@example.com from DOWNBEAT_ROLE_VIEWER.
    let restarted =
        start_with(&database, &provider, &[("DOWNBEAT_ROLE_OPERATOR", "op@example.com")], &[], Some(&cookie_key)).await;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // Requesting /runs returns 303 to /auth/sign-in?return=%2Fruns AND clears session cookie.
    let full = http.get(format!("{}/runs", restarted.base)).header("cookie", &viewer_cookie).send().await.unwrap();
    assert_eq!(full.status(), 303);
    assert_eq!(full.headers()["location"], "/auth/sign-in?return=%2Fruns");
    let [cleared] = set_cookies(&full, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");

    // Visiting /auth/sign-in?return=/runs with old cookie renders 200 Sign in page AND clears cookie
    // (zero redirect loop).
    let sign_in_page = http
        .get(format!("{}/auth/sign-in?return=/runs", restarted.base))
        .header("cookie", &viewer_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(sign_in_page.status(), 200);
    let [cleared_on_sign_in] = set_cookies(&sign_in_page, SESSION).try_into().unwrap();
    assert!(
        cleared_on_sign_in.starts_with(&format!("{SESSION}=;")) && cleared_on_sign_in.contains("Max-Age=0"),
        "{cleared_on_sign_in}"
    );
    let body = sign_in_page.text().await.unwrap();
    assert!(body.contains("Sign in"), "{body}");

    // Partial refresh sends X-Downbeat-Redirect AND clears session cookie.
    let partial = Console::with_cookie(&restarted.base, &viewer_cookie).refresh("/runs").await;
    assert_eq!(partial.status(), 200);
    assert_eq!(partial.headers()["x-downbeat-redirect"], "/auth/sign-in?return=%2Fruns");
    let [cleared_partial] = set_cookies(&partial, SESSION).try_into().unwrap();
    assert!(
        cleared_partial.starts_with(&format!("{SESSION}=;")) && cleared_partial.contains("Max-Age=0"),
        "{cleared_partial}"
    );
}

fn assert_no_unauthorized_controls(path: &str, html: &scraper::Html) {
    let form_sel = scraper::Selector::parse("form[method=\"post\"]").unwrap();
    for form in html.select(&form_sel) {
        let action = form.value().attr("action").unwrap_or("");
        assert_eq!(action, "/auth/sign-out", "unauthorized POST form on {path}: action={action:?}");
    }

    let link_sel = scraper::Selector::parse("a[href]").unwrap();
    for link in html.select(&link_sel) {
        let href = link.value().attr("href").unwrap_or("");
        let path_only = href.split('?').next().unwrap_or(href);
        let is_action_link = path_only.ends_with("/start")
            || path_only.ends_with("/backfill")
            || path_only.starts_with("/pauses/")
            || path_only.ends_with("/mark-succeeded");
        assert!(!is_action_link, "unauthorized action link on {path}: href={href:?}");
    }

    for selector in [
        "#everything-pause",
        "#everything-resume",
        "a[data-test=\"start\"]",
        "a[data-test=\"backfill\"]",
        "a[data-test=\"pause\"]",
        "a[data-test=\"mark-succeeded\"]",
        "a[data-test=\"run-again\"]",
        "a[data-test=\"start-awaited\"]",
        "[data-test=\"remove-override\"]",
        "[data-test=\"retry\"]",
        "[data-test=\"retry-all\"]",
        "[data-test=\"confirm\"]",
        "[data-test=\"ask-mark\"]",
        "[data-test=\"cancel-chain\"]",
        "[data-test=\"cancel-backfill\"]",
        "[data-test=\"run-now\"]",
    ] {
        let sel = scraper::Selector::parse(selector).unwrap();
        assert!(html.select(&sel).next().is_none(), "unauthorized control {selector} rendered on {path}");
    }
}

async fn seed_failed_scheduled_run_today(database: &Database) -> Uuid {
    let failed_chain_id = Uuid::new_v4();
    let failed_today_run = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'runtime_rules', 'expected_but_never_fires')",
    )
    .bind(failed_chain_id)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, schedule, chain_id, input,
                                   input_hash, turn_key, status, reason, finished_at, for_date)
         VALUES ($1, 'expected_but_never_fires', 'default', 0,
                 (CURRENT_DATE::timestamp AT TIME ZONE 'UTC') + interval '3 hours',
                 'schedule', 'expected_but_never_fires', $2, 'null'::jsonb, md5($1::text),
                 'expected_but_never_fires@' || CURRENT_DATE::text || ':' || md5($1::text),
                 'failed', 'seeded failure', now(), CURRENT_DATE)",
    )
    .bind(failed_today_run)
    .bind(failed_chain_id)
    .execute(&database.pool)
    .await
    .unwrap();
    failed_chain_id
}

/// Only who may turn a date off has the way to the calendar's checkboxes, and the boxes once they are asked for.
async fn assert_calendar_ticks_by_role(viewer: &Console, op: &Console, day: &str) {
    let picking = format!("{day}&pick=1");
    let boxes = async |person: &Console| person.page(&picking).await.attribute("td.tick input", "name").is_some();
    assert!(op.page(day).await.text("pick").is_some() && boxes(op).await, "an operator turns dates off");
    for path in [day, &picking] {
        assert!(!viewer.page(path).await.html.html().contains("Turn off"), "a viewer does not: {path}");
    }
    assert!(!boxes(viewer).await);
}

/// The overview still says to a viewer why a run failed, and that they cannot retry it.
async fn assert_overview_by_role(viewer: &Console, op: &Console, failed_run: Uuid) {
    let path = format!("/?ask={failed_run}");
    assert_eq!(viewer.page("/").await.text("details").as_deref(), Some("Details…"), "it leads to why");
    let page = viewer.page(&path).await;
    assert_no_unauthorized_controls(&path, &page.html);
    let asked = page.text("ask").unwrap();
    assert!(asked.contains("You cannot retry it"), "{asked}");
    let row = texts(&page, "tr.open [data-test=why]");
    assert!(!row.is_empty() && !row[0].is_empty(), "the row says why it failed: {row:?}");
    let overview = op.page(&path).await;
    for control in ["retry", "confirm", "ask-mark", "resume"] {
        assert!(overview.text(control).is_some(), "operator must see {control} on the overview");
    }
}

#[tokio::test]
async fn viewer_ui_hides_all_unauthorized_controls_and_operator_keeps_them() {
    let database = Database::fresh().await;
    let (provider, console) = setup(
        &database,
        &[("DOWNBEAT_ROLE_VIEWER", "viewer@example.com"), ("DOWNBEAT_ROLE_OPERATOR", "op@example.com")],
    )
    .await;

    // Seed fixtures: queued/waiting run + chain, failed unscheduled run, failed scheduled run today
    // (for calendar board, calendar list, and chain Retry controls), pauses (task, queue, everything),
    // running backfill, ended not-done backfill, and calendar override today.
    let (chain_id, queued_run) = seed_queued_run(&database, "basics", "echo").await;
    let failed_run = ended_yesterday(&database.pool, Ended::new("panics", "failed")).await;
    let failed_chain_id = seed_failed_scheduled_run_today(&database).await;

    provider.next("op@example.com");
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op = Console::with_cookie(&console.base, &op_cookie);
    op.act("/pauses/task/echo", &[("note", "seeded pause"), ("until_resumed", "true")]).await;
    op.act("/pauses/queue/default", &[("note", "seeded queue pause"), ("until_resumed", "true")]).await;
    op.act("/pauses/all/all", &[("note", "seeded all pause"), ("until_resumed", "true")]).await;

    let today: String = sqlx::query_scalar("SELECT CURRENT_DATE::text").fetch_one(&database.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ('report', CURRENT_DATE, 'seeded override', 'op@example.com')",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let running_backfill: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, state, created_by)
         VALUES ('dated', '2030-01-07', '2030-01-08', '2030-01-07', 'running', 'op@example.com') RETURNING backfill_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let ended_backfill: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, state, reason, created_by)
         VALUES ('dated', '2030-01-01', '2030-01-02', '2030-01-02', 'failed', '1 of 2 dates not done', 'op@example.com')
         RETURNING backfill_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    // Viewer: every read page hides all unauthorized controls and shows the viewer role badge.
    provider.next("viewer@example.com");
    let viewer_cookie = sign_in(&console.base).await.unwrap();
    let viewer = Console::with_cookie(&console.base, &viewer_cookie);

    let failed_run_path = format!("/runs/{failed_run}");
    let queued_run_path = format!("/runs/{queued_run}");
    let chain_path = format!("/chains/{chain_id}");
    let failed_chain_path = format!("/chains/{failed_chain_id}");
    let running_bf_path = format!("/backfills/{running_backfill}");
    let ended_bf_path = format!("/backfills/{ended_backfill}");
    let calendar_day = format!("/calendar?date={today}");
    let calendar_sched = format!("/calendar?date={today}&schedule=report");
    let calendar_failed_sched = format!("/calendar?date={today}&schedule=expected_but_never_fires");

    for path in [
        "/",
        "/tasks",
        "/tasks/panics",
        "/tasks/echo",
        "/tasks/report",
        "/tasks/dated",
        "/pipelines/basics",
        "/runs",
        failed_run_path.as_str(),
        queued_run_path.as_str(),
        chain_path.as_str(),
        failed_chain_path.as_str(),
        running_bf_path.as_str(),
        ended_bf_path.as_str(),
        "/queues",
        calendar_day.as_str(),
        calendar_sched.as_str(),
        calendar_failed_sched.as_str(),
        "/audit",
    ] {
        let page = viewer.page(path).await;
        assert_no_unauthorized_controls(path, &page.html);
        let role_sel = scraper::Selector::parse("[data-test=\"role\"]").unwrap();
        let role = page.html.select(&role_sel).next().unwrap_or_else(|| panic!("missing role badge on {path}"));
        assert_eq!(role.text().collect::<String>(), "viewer");
        assert_eq!(role.value().attr("title"), Some("views everything"));
    }

    assert_calendar_ticks_by_role(&viewer, &op, &calendar_day).await;
    assert_overview_by_role(&viewer, &op, failed_run).await;

    // Operator: sidebar shows operator role badge and normal controls are present.
    let op_task = op.page("/tasks/report").await;
    let role_sel = scraper::Selector::parse("[data-test=\"role\"]").unwrap();
    let op_role = op_task.html.select(&role_sel).next().expect("operator role badge");
    assert_eq!(op_role.text().collect::<String>(), "operator");
    assert_eq!(op_role.value().attr("title"), Some("views everything; everywhere: every action"));
    assert!(op_task.html.select(&scraper::Selector::parse("[data-test=\"start\"]").unwrap()).next().is_some());
    assert!(op_task.html.select(&scraper::Selector::parse("[data-test=\"pause\"]").unwrap()).next().is_some());

    let op_queues = op.page("/queues").await;
    assert!(op_queues.html.select(&scraper::Selector::parse("#everything-resume").unwrap()).next().is_some());

    let op_cal = op.page(&calendar_day).await;
    let retry_sel = scraper::Selector::parse("[data-test=\"retry\"]").unwrap();
    assert!(op_cal.html.select(&retry_sel).next().is_some(), "operator must see calendar board retry button");

    let op_cal_sched = op.page(&calendar_failed_sched).await;
    assert!(op_cal_sched.html.select(&retry_sel).next().is_some(), "operator must see calendar list retry button");

    let op_failed_chain = op.page(&failed_chain_path).await;
    assert!(op_failed_chain.html.select(&retry_sel).next().is_some(), "operator must see chain retry button");
}

#[tokio::test]
async fn unconfigured_console_omits_role_badge_and_access_areas() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com")]).await;

    provider.next("asha@example.com");
    let cookie = sign_in(&console.base).await.unwrap();
    let client = Console::with_cookie(&console.base, &cookie);

    let page = client.page("/tasks/echo").await;
    let role_sel = scraper::Selector::parse("[data-test=\"role\"]").unwrap();
    assert!(page.html.select(&role_sel).next().is_none(), "unconfigured console must omit role badge");
    let areas_sel = scraper::Selector::parse("[data-test=\"access-areas\"]").unwrap();
    assert!(page.html.select(&areas_sel).next().is_none(), "unconfigured console must omit access-areas");
    let person_sel = scraper::Selector::parse("[data-test=\"person\"]").unwrap();
    let person_text: String = page.html.select(&person_sel).next().unwrap().text().collect();
    assert!(!person_text.contains(" ·  · "), "must not have double separator: {person_text:?}");
}

async fn start_local_console(database: &Database, role: Option<&str>) -> (App, Console) {
    let listen = format!("127.0.0.1:{}", free_port());
    let mut env = vec![("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LISTEN", listen.as_str())];
    if let Some(role) = role {
        env.push(("DOWNBEAT_LOCAL_ROLE", role));
    }
    let app = App::with_env(database, &["server"], ScheduleGroup::Base, &env);
    let base = format!("http://{listen}");
    wait_until_up(&base).await;
    (app, Console::new(&base))
}

#[tokio::test]
async fn local_console_respects_local_role_and_preserves_unset_sidebar() {
    let database = Database::fresh().await;

    // DOWNBEAT_LOCAL_ROLE=operator: shows `operator` badge and mutating POST succeeds.
    let (op_app, op) = start_local_console(&database, Some("operator")).await;
    let op_page = op.page("/tasks/echo").await;
    assert_eq!(op_page.text("person").as_deref(), Some("local@localhost · operator · local mode"));
    assert_eq!(op_page.text("role").as_deref(), Some("operator"));
    assert_eq!(
        op_page.attribute("[data-test=\"role\"]", "title").as_deref(),
        Some("views everything; everywhere: every action")
    );
    op.act("/pauses/task/echo", &[("note", "local op"), ("until_resumed", "true")]).await;
    drop(op_app);

    // DOWNBEAT_LOCAL_ROLE=viewer: shows `viewer` badge, hides mutating controls, returns 403 on POST.
    let audit_before = audit_count(&database).await;
    let (viewer_app, viewer) = start_local_console(&database, Some("viewer")).await;
    for path in ["/", "/tasks", "/tasks/echo", "/queues", "/runs", "/audit"] {
        let page = viewer.page(path).await;
        assert_eq!(page.text("person").as_deref(), Some("local@localhost · viewer · local mode"));
        assert_eq!(page.text("role").as_deref(), Some("viewer"));
        assert_eq!(page.attribute("[data-test=\"role\"]", "title").as_deref(), Some("views everything"));
        assert_no_unauthorized_controls(path, &page.html);
    }
    let csrf = viewer.csrf().await;
    assert_eq!(viewer.get("/tasks/echo/start").await.status, 403);
    assert_post_variants_forbidden(&viewer, &csrf, "/tasks/echo/start", &[("f_text", "hi")]).await;
    assert_post_variants_forbidden(&viewer, &csrf, "/pauses/task/echo/resume", &[]).await;
    assert_eq!(audit_count(&database).await, audit_before, "local viewer refusals must not add audit rows");
    drop(viewer_app);

    // Unset DOWNBEAT_LOCAL_ROLE: preserves exact `local@localhost · local mode` with no role badge.
    let (_default_app, default_console) = start_local_console(&database, None).await;
    let default_page = default_console.page("/tasks/echo").await;
    assert_eq!(default_page.text("person").as_deref(), Some("local@localhost · local mode"));
    assert_eq!(default_page.text("role"), None);
    assert!(default_page.html.select(&scraper::Selector::parse("[data-test=\"start\"]").unwrap()).next().is_some());
}
