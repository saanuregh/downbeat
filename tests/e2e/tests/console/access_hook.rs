//! Tier 2 `Definition::access_for` in the console: write-only person refused at `/auth/callback`
//! with 403 and no cookie, area-scoped operator sidebar badge/tooltip, pipeline & task access-area
//! display, hidden cross-area `way_out` (`start-awaited`) and withheld `mark-succeeded`, hook
//! error/panic returning 503 while preserving the session cookie, and worker task state `S` never
//! built in `server`.

use downbeat::rpc::{Client, methods};
use downbeat_e2e::{ACCESS_FAIL_FILE, ACCESS_MODE, STATE_BUILDS_DIR, ScheduleGroup};
use uuid::Uuid;

use crate::fake_provider::{SESSION, setup, sign_in, start_with};
use crate::support::console::{Console, set_cookies};
use crate::support::rpc::new_key;
use crate::support::{App, Database, Ended, SOON, ended_yesterday, eventually, free_port, wait_until_up};

async fn assert_backfill_preview_hides_disallowed_options(
    database: &Database,
    op: &Console,
    scoped: &Console,
    scoped_csrf: &str,
) {
    let op_csrf = op.csrf().await;
    let backfill_path = "/tasks/starts_two_waiters/backfill";
    let preview_html = |body: &str| scraper::Html::parse_document(body);

    let op_blocked_resp =
        op.post(backfill_path, &[("csrf", &op_csrf), ("from", "2026-01-06"), ("to", "2026-01-06")]).await;
    assert_eq!(op_blocked_resp.status(), 200);
    let op_blocked = preview_html(&op_blocked_resp.text().await.unwrap());
    let scoped_blocked_resp =
        scoped.post(backfill_path, &[("csrf", scoped_csrf), ("from", "2026-01-06"), ("to", "2026-01-06")]).await;
    assert_eq!(scoped_blocked_resp.status(), 200);
    let scoped_blocked = preview_html(&scoped_blocked_resp.text().await.unwrap());

    let run_first_sel =
        scraper::Selector::parse("input[name=\"choice.first_chained_waiter\"][value=\"run_first\"]").unwrap();
    let ignore_radio_sel =
        scraper::Selector::parse("input[name=\"choice.first_chained_waiter\"][value=\"ignore_conditions\"]").unwrap();
    let leave_radio_sel =
        scraper::Selector::parse("input[name=\"choice.first_chained_waiter\"][value=\"leave_out\"]").unwrap();
    assert!(op_blocked.select(&run_first_sel).next().is_some(), "operator sees run_first for downstream task");
    assert!(
        op_blocked.select(&ignore_radio_sel).next().is_some(),
        "operator sees ignore_conditions for downstream task"
    );
    assert!(
        scoped_blocked.select(&run_first_sel).next().is_none(),
        "scoped must not see run_first for disallowed task"
    );
    assert!(
        scoped_blocked.select(&ignore_radio_sel).next().is_none(),
        "scoped must not see ignore_conditions for disallowed task"
    );
    assert!(scoped_blocked.select(&leave_radio_sel).next().is_some(), "scoped still sees leave_out");

    // Seed a success of `awaited_by_a_waiter` on 2026-01-06 so `first_chained_waiter` is no longer
    // blocked and renders in the plan table's `<select>` instead of a question.
    let awaited_chain = Uuid::new_v4();
    let awaited_run = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'condition_rules', 'awaited_by_a_waiter')")
        .bind(awaited_chain)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, finished_at, for_date)
         VALUES ($1, 'awaited_by_a_waiter', 'default', 0, now(), 'client', $2, 'null'::jsonb, md5($1::text),
                 'awaited_by_a_waiter@2026-01-06:' || md5($1::text), 'succeeded', 'Done.', now(), '2026-01-06')",
    )
    .bind(awaited_run)
    .bind(awaited_chain)
    .execute(&database.pool)
    .await
    .unwrap();

    let op_unblocked_resp =
        op.post(backfill_path, &[("csrf", &op_csrf), ("from", "2026-01-06"), ("to", "2026-01-06")]).await;
    assert_eq!(op_unblocked_resp.status(), 200);
    let op_unblocked = preview_html(&op_unblocked_resp.text().await.unwrap());
    let scoped_unblocked_resp =
        scoped.post(backfill_path, &[("csrf", scoped_csrf), ("from", "2026-01-06"), ("to", "2026-01-06")]).await;
    assert_eq!(scoped_unblocked_resp.status(), 200);
    let scoped_unblocked = preview_html(&scoped_unblocked_resp.text().await.unwrap());

    let ignore_opt_sel =
        scraper::Selector::parse("select[name=\"choice.first_chained_waiter\"] option[value=\"ignore_conditions\"]")
            .unwrap();
    let leave_opt_sel =
        scraper::Selector::parse("select[name=\"choice.first_chained_waiter\"] option[value=\"leave_out\"]").unwrap();
    assert!(op_unblocked.select(&ignore_opt_sel).next().is_some(), "operator sees Run anyway option in plan table");
    assert!(
        scoped_unblocked.select(&ignore_opt_sel).next().is_none(),
        "scoped must not see Run anyway option for disallowed downstream task"
    );
    assert!(scoped_unblocked.select(&leave_opt_sel).next().is_some(), "scoped still sees Leave out option");
}

async fn assert_queue_pause_console(
    provider: &crate::fake_provider::Provider,
    base: &str,
    role_sel: &scraper::Selector,
) {
    provider.next("queueops@example.com");
    let queue_ops_cookie = sign_in(base).await.unwrap();
    let queue_ops = Console::with_cookie(base, &queue_ops_cookie);
    let queues_page = queue_ops.page("/queues").await;
    let queue_role = queues_page.html.select(role_sel).next().expect("queue_ops role badge");
    assert_eq!(queue_role.text().collect::<String>(), "limited");
    assert_eq!(queue_role.value().attr("title"), Some("views everything; queue quick: pause, resume"));

    let pause_quick = scraper::Selector::parse("#pause-quick").unwrap();
    let resume_quick = scraper::Selector::parse("#resume-quick").unwrap();
    let pause_default = scraper::Selector::parse("#pause-default").unwrap();
    let pause_everything = scraper::Selector::parse("#everything-pause").unwrap();
    assert!(queues_page.html.select(&pause_quick).next().is_some(), "queue_ops sees Pause… on quick");
    assert!(queues_page.html.select(&pause_default).next().is_none(), "queue_ops must not see Pause… on default");
    assert!(queues_page.html.select(&pause_everything).next().is_none(), "queue_ops must not see Pause everything…");

    assert_eq!(queue_ops.get("/pauses/queue/quick").await.status, 200);
    queue_ops.act("/pauses/queue/quick", &[("note", "drain quick"), ("until_resumed", "true")]).await;
    let queues_paused = queue_ops.page("/queues").await;
    assert!(queues_paused.html.select(&resume_quick).next().is_some(), "queue_ops sees Resume on paused quick");
    assert!(queues_paused.html.select(&pause_default).next().is_none());
    assert!(queues_paused.html.select(&pause_everything).next().is_none());
    queue_ops.act("/pauses/queue/quick/resume", &[]).await;

    let queue_csrf = queue_ops.csrf().await;
    for path in ["/pauses/queue/default", "/pauses/all/everything"] {
        assert_eq!(queue_ops.get(path).await.status, 403, "GET {path}");
        let posted = queue_ops
            .post(path, &[("csrf", &queue_csrf), ("note", "nope"), ("until_resumed", "true"), ("confirm", "yes")])
            .await;
        assert_eq!(posted.status(), 403, "POST {path}");
    }
    assert_eq!(queue_ops.get("/pauses/queue/no_such_queue").await.status, 404);
}

#[tokio::test]
async fn console_tier2_write_only_scoped_ui_and_hook_failures() {
    let database = Database::fresh().await;
    let fail_dir = std::env::temp_dir().join(format!("e2e-console-access-fail-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&fail_dir).unwrap();
    let fail_file = fail_dir.join("mode");
    let fail_file_str = fail_file.to_str().unwrap().to_owned();

    // Start provider + console with E2E_ACCESS_MODE=custom and no ALLOWED_* vars
    // (Definition::access_for alone gates console sign-in).
    let (provider, console) = setup(&database, &[(ACCESS_MODE, "custom")]).await;
    drop(console);
    let console = start_with(
        &database,
        &provider,
        &[],
        &[(ACCESS_MODE, "custom"), (ACCESS_FAIL_FILE, fail_file_str.as_str())],
        None,
    )
    .await;

    // 1. Write-only person (`writeonly@example.com`) is refused at /auth/callback with 403 and NO
    //    session cookie (`sign_in` asserts zero SESSION Set-Cookie on refusal).
    provider.next("writeonly@example.com");
    assert_eq!(sign_in(&console.base).await, Err(403));

    // 2. Sign in as `op@example.com` and `scoped@example.com`.
    provider.next("op@example.com");
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op = Console::with_cookie(&console.base, &op_cookie);

    provider.next("scoped@example.com");
    let scoped_cookie = sign_in(&console.base).await.unwrap();
    let scoped = Console::with_cookie(&console.base, &scoped_cookie);

    // 3. Sidebar shows [data-test="role"] "limited: basics, upstream" with Access::Display on title,
    //    and /pipelines/basics + /tasks/echo show [data-test="access-areas"] "basics".
    let pipeline_page = scoped.page("/pipelines/basics").await;
    let role_sel = scraper::Selector::parse("[data-test=\"role\"]").unwrap();
    let role = pipeline_page.html.select(&role_sel).next().expect("scoped role badge");
    assert_eq!(role.text().collect::<String>(), "limited: basics, upstream");
    assert_eq!(
        role.value().attr("title"),
        Some("views everything; in basics: every action except mark_succeeded; in upstream: every action")
    );
    let areas_sel = scraper::Selector::parse("[data-test=\"access-areas\"]").unwrap();
    let pipeline_areas: String =
        pipeline_page.html.select(&areas_sel).next().expect("pipeline access-areas").text().collect();
    assert_eq!(pipeline_areas.trim(), "access area: basics");

    let echo_page = scoped.page("/tasks/echo").await;
    let task_areas: String = echo_page.html.select(&areas_sel).next().expect("task access-areas").text().collect();
    assert_eq!(task_areas.trim(), "basics");

    // Verify startup info logs for Tier 2 console sign-in gating and active authority.
    let log = console.log();
    assert!(log.contains("Definition::access_for alone gates console sign-in"), "{log}");
    assert!(log.contains("access control active"), "{log}");

    // 4. `way_out` ([data-test="start-awaited"]) is hidden on a run of `waits_for_awaited` (UPSTREAM)
    //    waiting for `awaited_by_a_waiter` (DOWNSTREAM, disallowed for scoped), while visible to `op`.
    op.act("/tasks/waits_for_awaited/start", &[("for_date", "2026-01-05")]).await;
    eventually(
        &database.pool,
        "SELECT count(*) = 1 FROM downbeat.run WHERE task_name = 'waits_for_awaited' AND queued_because = 'waiting_for_task'",
        SOON,
    )
    .await;
    let waiting_run: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE task_name = 'waits_for_awaited'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let waiting_path = format!("/runs/{waiting_run}");
    let start_awaited_sel = scraper::Selector::parse("[data-test=\"start-awaited\"]").unwrap();

    let op_waiting = op.page(&waiting_path).await;
    assert!(
        op_waiting.html.select(&start_awaited_sel).next().is_some(),
        "operator must see start-awaited way_out on {waiting_path}"
    );
    let scoped_waiting = scoped.page(&waiting_path).await;
    assert!(
        scoped_waiting.html.select(&start_awaited_sel).next().is_none(),
        "scoped user must NOT see start-awaited for disallowed awaited_by_a_waiter"
    );

    // 5. `mark-succeeded` button is hidden on `echo` failed run, and GET + POST return 403.
    let failed_echo = ended_yesterday(&database.pool, Ended::new("echo", "failed")).await;
    let failed_path = format!("/runs/{failed_echo}");
    let mark_path = format!("/runs/{failed_echo}/mark-succeeded");
    let mark_sel = scraper::Selector::parse("[data-test=\"mark-succeeded\"]").unwrap();

    assert!(op.page(&failed_path).await.html.select(&mark_sel).next().is_some(), "operator sees mark-succeeded");
    assert!(
        scoped.page(&failed_path).await.html.select(&mark_sel).next().is_none(),
        "scoped user must not see mark-succeeded on echo"
    );
    assert_eq!(scoped.get(&mark_path).await.status, 403);
    let csrf = scoped.csrf().await;
    let post_mark = scoped.post(&mark_path, &[("csrf", &csrf), ("note", "try"), ("confirm", "yes")]).await;
    assert_eq!(post_mark.status(), 403);

    // 5b. Backfill preview hides disallowed `RunFirst` and `IgnoreConditions` options for tasks
    //     outside the caller's areas (both in blocked questions and in the plan table select).
    assert_backfill_preview_hides_disallowed_options(&database, &op, &scoped, &csrf).await;

    // 5c. Queue-scoped caller (`queueops@example.com`) sees Pause/Resume on `quick` ONLY,
    //     hides them on `default` and hides `Pause everything…`, and can pause/resume `quick`
    //     while `default` and `all` return 403.
    assert_queue_pause_console(&provider, &console.base, &role_sel).await;

    // 6. Hook error & panic on Console: HTTP 503 with NO Set-Cookie removal header (preserves cookie),
    //    and removing the fail file makes the SAME cookie immediately succeed (200) again.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    for mode in ["err", "panic"] {
        std::fs::write(&fail_file, mode).unwrap();
        let resp = http.get(format!("{}/runs", console.base)).header("cookie", &scoped_cookie).send().await.unwrap();
        assert_eq!(resp.status(), 503, "{mode}: expected 503");
        assert!(
            set_cookies(&resp, SESSION).is_empty(),
            "{mode}: 503 must preserve session cookie (no Set-Cookie removal)"
        );
    }

    std::fs::remove_file(&fail_file).unwrap();
    let recovered = http.get(format!("{}/runs", console.base)).header("cookie", &scoped_cookie).send().await.unwrap();
    assert_eq!(recovered.status(), 200, "same cookie must immediately succeed after hook recovers");

    let _ = std::fs::remove_dir_all(&fail_dir);
}

#[tokio::test]
async fn server_never_builds_worker_state_under_access_for() {
    let database = Database::fresh().await;
    let state_dir = std::env::temp_dir().join(format!("e2e-state-builds-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&state_dir).unwrap();
    let state_dir_str = state_dir.to_str().unwrap().to_owned();

    // Start a fake provider (via a quick throwaway setup, then stop its server+worker) so we can
    // launch a pure `server`-only process with BOTH RPC and Console enabled.
    let (provider, throwaway) = setup(&database, &[(ACCESS_MODE, "custom")]).await;
    drop(throwaway);

    let (ops_key, ops_hash) = new_key();
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let base = format!("http://{listen}");
    let api_keys = format!("ops={ops_hash}");
    let cookie_key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9_u8; 64]);

    let _server = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_CONSOLE_URL", base.as_str()),
            ("DOWNBEAT_OIDC_ISSUER", provider.base.as_str()),
            ("DOWNBEAT_OIDC_CLIENT_ID", "console"),
            ("DOWNBEAT_OIDC_CLIENT_SECRET", "secret"),
            ("DOWNBEAT_COOKIE_KEY", cookie_key.as_str()),
            (ACCESS_MODE, "custom"),
            (STATE_BUILDS_DIR, state_dir_str.as_str()),
        ],
    );
    wait_until_up(&base).await;

    // Exercise `.access_for` over RPC.
    let rpc = Client::new(&base, &ops_key);
    let tasks = rpc.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());

    // Exercise `.access_for` over Console sign-in and page read.
    provider.next("op@example.com");
    let cookie = sign_in(&base).await.unwrap();
    let console = Console::with_cookie(&base, &cookie);
    console.page("/tasks/echo").await;

    // Worker task state S must NEVER have been built in `server`.
    let builds: Vec<_> = std::fs::read_dir(&state_dir).unwrap().collect();
    assert!(builds.is_empty(), "server must never build state S, found: {builds:?}");

    let _ = std::fs::remove_dir_all(&state_dir);
}
