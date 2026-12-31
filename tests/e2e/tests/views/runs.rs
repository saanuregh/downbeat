//! What a list of queued and running runs says about each one: the status, the reason worked out
//! for every queued state, the running sentences, and the numbers taken from the task and its
//! history. The list and the single-run view must agree, and the tasks and queues lists must say the
//! same.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{PauseKind, PauseRequest, QueuedBecause, RunStatus, RunView, RunsQuery, TaskView};
use support::Database;
use support::rpc::{Rpc, local_rpc_without_worker};
use support::{Console, Ended, ended_yesterday};
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x1000 + n)
}

/// Queued and running runs in every state the views work out, newest first by id. Times that
/// sweeps or due checks read are relative to now; the rest are fixed. Worker `w1` serves `default`.
const SEED: &str = "
INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
VALUES ('00000000-0000-0000-0000-000000000c00', 'basics', 'echo');

INSERT INTO downbeat.worker (worker_id, queues, build) VALUES ('w1', '{\"default\": 2}', 'test');

INSERT INTO downbeat.pause (kind, name, until, paused_by, note) VALUES
    ('task', 'echo', NULL, 'alice', 'deploy'),
    ('queue', 'quick', '2999-01-01 00:00:00+00', 'bob', 'maintenance'),
    ('task', 'noop', '2020-01-01 00:00:00+00', 'carol', 'ended long ago');

INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                  status, reason, started_at, finished_at, dry_run, for_date)
SELECT gen_random_uuid(), 'noop', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000c00'::uuid, now(),
       'succeeded', 'Succeeded.', now() - interval '10 seconds', now(), false, CURRENT_DATE
  FROM generate_series(1, 5) AS n
UNION ALL
SELECT gen_random_uuid(), 'counts', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000c00'::uuid, now(),
       'succeeded', 'Succeeded.', now() - interval '10 seconds', now(), false, CURRENT_DATE
  FROM generate_series(1, 4)
UNION ALL
SELECT gen_random_uuid(), 'single', 'default', 0, now(), 'client', '00000000-0000-0000-0000-000000000c00'::uuid, now(),
       'succeeded', 'Succeeded.', now() - interval '10 seconds', now(), false, CURRENT_DATE
  FROM generate_series(1, 5);

INSERT INTO downbeat.run (run_id, task_name, queue, status, run_at, due_at, started_by, chain_id, input, turn_key,
                          calls, failures, queued_because, reason, lease_owner, lease_expires_at,
                          function_started_at, started_at, progress, checkpoint, created_at, for_date)
SELECT run_id::uuid, task, queue, state, run_at, now() - interval '1 second' * n, 'client',
       '00000000-0000-0000-0000-000000000c00'::uuid, '{\"n\": 1}'::jsonb, turn_key, calls, failures, because, reason, owner,
       CASE WHEN state = 'running' THEN now() + interval '1 hour' END, function_started, first_started, progress,
       checkpoint, now() - interval '1 second' * n, CURRENT_DATE
  FROM (VALUES
    (1, '00000000-0000-0000-0000-000000001001', 'echo', 'default', 'queued', '2026-01-01 00:00:00+00'::timestamptz,
        NULL, 0, 0, NULL, NULL, NULL, NULL::timestamptz, NULL::timestamptz, NULL, NULL::jsonb),
    (2, '00000000-0000-0000-0000-000000001002', 'noop', 'quick', 'queued', '2999-01-01 00:00:00+00',
        NULL, 0, 0, 'scheduled_later', NULL, NULL, NULL, NULL, NULL, NULL),
    (3, '00000000-0000-0000-0000-000000001003', 'single', 'default', 'queued', '2026-01-01 00:00:00+00',
        'single', 0, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
    (4, '00000000-0000-0000-0000-000000001004', 'per_account', 'default', 'queued', '2026-01-01 00:00:00+00',
        'per_account:acme', 0, 0, 'waiting_turn', NULL, NULL, NULL, NULL, NULL, NULL),
    (5, '00000000-0000-0000-0000-000000001005', 'counts', 'default', 'queued', '2999-01-01 00:00:00+00',
        'counts:x', 0, 0, 'not_ready', 'told', NULL, NULL, NULL, NULL, NULL),
    (6, '00000000-0000-0000-0000-000000001006', 'flaky', 'default', 'queued', '2999-01-01 00:00:00+00',
        'flaky:alone', 1, 1, 'waiting_turn', 'stale', NULL, NULL, '2026-01-01 00:00:00+00', NULL, NULL),
    (7, '00000000-0000-0000-0000-000000001007', 'waits_for_file', 'default', 'queued', '2999-01-01 00:00:00+00',
        NULL, 0, 0, 'not_ready', 'told to wait', NULL, NULL, NULL, NULL, NULL),
    (8, '00000000-0000-0000-0000-000000001008', 'waits_for_file', 'default', 'queued', '2999-01-01 12:34:56+00',
        NULL, 0, 0, 'scheduled_later', NULL, NULL, NULL, NULL, NULL, NULL),
    (9, '00000000-0000-0000-0000-000000001009', 'single', 'default', 'running', '2026-01-01 00:00:00+00',
        'single', 1, 0, NULL, NULL, 'w1', now() - interval '2 hours', '2026-01-01 00:00:00+00', 'half', '{}'),
    (10, '00000000-0000-0000-0000-00000000100a', 'per_account', 'default', 'running', '2026-01-01 00:00:00+00',
        'per_account:acme', 1, 0, NULL, NULL, 'w1', NULL, '2026-01-01 00:00:00+00', NULL, NULL),
    (11, '00000000-0000-0000-0000-00000000100b', 'counts', 'default', 'queued', '2026-01-01 00:00:00+00',
        'counts:x', 1, 0, NULL, NULL, NULL, NULL, '2026-01-01 00:00:00+00', NULL, NULL),
    (12, '00000000-0000-0000-0000-00000000100c', 'sleeps', 'nobody_serves', 'queued', '2026-01-01 00:00:00+00',
        NULL, 0, 0, 'not_ready', 'told', NULL, NULL, NULL, NULL, NULL),
    (13, '00000000-0000-0000-0000-00000000100d', 'noop', 'default', 'running', '2026-01-01 00:00:00+00',
        NULL, 1, 0, NULL, NULL, 'w1', NULL, '2026-01-01 00:00:00+00', NULL, NULL),
    (14, '00000000-0000-0000-0000-00000000100e', 'noop', 'default', 'queued', '2026-01-01 00:00:00+00',
        NULL, 0, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL)
  ) AS seed (n, run_id, task, queue, state, run_at, turn_key, calls, failures, because, reason, owner,
             function_started, first_started, progress, checkpoint);
";

/// What a view says, with how long something has waited or run written as `{elapsed}`.
#[derive(Debug, PartialEq)]
struct Said {
    run_id: Uuid,
    status: String,
    queued_because: Option<String>,
    reason: String,
    attempt: i32,
    attempts: i32,
    calls: i32,
    expected_seconds: Option<i64>,
    pipeline: Option<String>,
    slow: bool,
    has_checkpoint: bool,
    progress: Option<String>,
}

fn said(view: &RunView) -> Said {
    Said {
        run_id: view.run_id,
        status: view.status.to_string(),
        queued_because: view.queued_because.map(|because| because.to_string()),
        reason: masked(&view.reason),
        attempt: view.attempt,
        attempts: view.attempts,
        calls: view.calls,
        expected_seconds: view.expected_seconds,
        pipeline: view.pipeline.clone(),
        slow: view.slow,
        has_checkpoint: view.has_checkpoint,
        progress: view.progress.clone(),
    }
}

/// The sentence with its elapsed time, such as `2h0m3s` after "Queued " or "for ", as `{elapsed}`.
fn masked(reason: &str) -> String {
    for lead in ["Queued ", " for "] {
        if let Some(at) = reason.find(lead) {
            let start = at + lead.len();
            let rest = &reason[start..];
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
            let token = &rest[..end];
            if !token.is_empty()
                && token.starts_with(|c: char| c.is_ascii_digit())
                && token.chars().all(|c| c.is_ascii_digit() || "dhms".contains(c))
            {
                return format!("{}{{elapsed}}{}", &reason[..start], &rest[end..]);
            }
        }
    }
    reason.to_owned()
}

#[allow(clippy::too_many_arguments)]
fn expect(
    n: u128,
    status: &str,
    because: Option<&str>,
    reason: &str,
    (attempt, attempts, calls): (i32, i32, i32),
    expected_seconds: Option<i64>,
    pipeline: &str,
    (slow, has_checkpoint, progress): (bool, bool, Option<&str>),
) -> Said {
    Said {
        run_id: id(n),
        status: status.to_owned(),
        queued_because: because.map(str::to_owned),
        reason: reason.to_owned(),
        attempt,
        attempts,
        calls,
        expected_seconds,
        pipeline: Some(pipeline.to_owned()),
        slow,
        has_checkpoint,
        progress: progress.map(str::to_owned),
    }
}

/// Our runs in a page, in its order; the server may have started others meanwhile.
async fn listed(rpc: &Rpc) -> Vec<RunView> {
    let page = rpc.call(methods::RunsList(RunsQuery::new().limit(200))).await;
    page.items.into_iter().filter(|view| (1..=14).any(|n| view.run_id == id(n))).collect()
}

/// What the list says about each seeded run, in its order.
fn expected() -> Vec<Said> {
    let plain = (false, false, None);
    let echo_held = "Held: paused by alice until resumed (deploy).";
    let busy = "Queued {elapsed}: every slot on queue default is busy.";
    vec![
        expect(1, "queued", Some("paused"), echo_held, (1, 1, 0), None, "basics", plain),
        expect(
            2,
            "queued",
            Some("paused"),
            "Held: paused by bob until 2999-01-01 00:00 UTC (maintenance).",
            (1, 1, 0),
            Some(10),
            "basics",
            plain,
        ),
        expect(
            3,
            "queued",
            Some("waiting_turn"),
            "Queued: waiting for run 00001009; this task runs one at a time per account.",
            (1, 2, 0),
            Some(10),
            "failures",
            plain,
        ),
        expect(
            4,
            "queued",
            Some("waiting_turn"),
            "Queued: waiting for run 0000100a; this task runs one at a time per account.",
            (1, 1, 0),
            None,
            "failures",
            plain,
        ),
        expect(
            5,
            "queued",
            Some("waiting_turn"),
            "Queued: waiting for run 0000100b, which is doing the same work.",
            (1, 3, 0),
            None,
            "failures",
            plain,
        ),
        expect(6, "queued", Some("no_free_worker"), busy, (2, 3, 1), None, "failures", plain),
        expect(7, "queued", Some("not_ready"), "told to wait", (1, 1, 0), None, "failures", plain),
        expect(8, "queued", Some("scheduled_later"), "Queued until 12:34:56 UTC.", (1, 1, 0), None, "failures", plain),
        expect(
            9,
            "running",
            None,
            "Running on w1 for {elapsed}.",
            (1, 2, 1),
            Some(10),
            "failures",
            (true, true, Some("half")),
        ),
        expect(10, "running", None, "Claimed by w1; preparing.", (1, 1, 1), None, "failures", plain),
        expect(11, "queued", Some("no_free_worker"), busy, (1, 3, 1), None, "failures", plain),
        expect(
            12,
            "queued",
            Some("no_free_worker"),
            "Queued {elapsed}: no running worker serves queue nobody_serves.",
            (1, 1, 0),
            None,
            "failures",
            plain,
        ),
        expect(13, "running", None, "Claimed by w1; preparing.", (1, 1, 1), Some(10), "basics", plain),
        expect(14, "queued", Some("no_free_worker"), busy, (1, 1, 0), Some(10), "basics", plain),
    ]
}

#[tokio::test]
async fn a_list_says_why_each_unfinished_run_waits_and_agrees_with_the_single_run_view() {
    let database = Database::fresh().await;
    sqlx::raw_sql(SEED).execute(&database.pool).await.unwrap();
    let rpc = local_rpc_without_worker(&database).await;

    let views = listed(&rpc).await;
    assert_eq!(views.iter().map(said).collect::<Vec<_>>(), expected());
    for view in &views {
        let mut single = rpc.call(methods::RunsGet { id: view.run_id }).await;
        assert!(single.detail.take().is_some(), "the single-run view has its detail");
        single.reason = masked(&single.reason);
        let mut listed = view.clone();
        listed.reason = masked(&listed.reason);
        assert_eq!(single, listed, "the list and the single-run view agree on {}", view.run_id);
    }

    let queues = rpc.call(methods::QueuesList {}).await;
    let counts = |name: &str| queues.iter().find(|queue| queue.name == name).unwrap().queued_because.clone();
    assert_eq!(counts("quick"), [(QueuedBecause::Paused, 1)].into());
    assert_eq!(counts("nobody_serves"), [(QueuedBecause::NoFreeWorker, 1)].into());

    let request = PauseRequest::new("all stop").until_resumed();
    let _: downbeat::rpc::types::Done =
        rpc.call(methods::PausesAdd { kind: PauseKind::All, name: None, request }).await;
    let everything = "Held: paused by local until resumed (all stop).";
    for view in listed(&rpc).await {
        if view.status == RunStatus::Queued {
            assert_eq!(
                (view.queued_because.map(QueuedBecause::as_str), view.reason.as_str()),
                (Some("paused"), everything),
                "{}",
                view.run_id
            );
        }
    }
}

#[tokio::test]
async fn the_tasks_and_queues_lists_show_each_ones_history_schedules_and_queued_runs() {
    let database = Database::fresh().await;
    sqlx::raw_sql(SEED).execute(&database.pool).await.unwrap();
    // `report` is in every schedule group; paused, it adds no run between the reads below.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('schedule', 'report', 'test', 'held')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    // `expected_often` has waited since a failure an hour ago, so it is overdue.
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           status, reason, started_at, finished_at, dry_run, for_date)
         VALUES (gen_random_uuid(), 'expected_often', 'default', 0, now(), 'client',
                 '00000000-0000-0000-0000-000000000c00', now() - interval '1 hour', 'failed', 'Failed.',
                 now() - interval '1 hour', now() - interval '1 hour', false, CURRENT_DATE)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let rpc = local_rpc_without_worker(&database).await;

    let schedules_before = rpc.call(methods::SchedulesList { task: None }).await;
    let tasks = rpc.call(methods::TasksList {}).await;
    let queues = rpc.call(methods::QueuesList {}).await;
    let schedules_after = rpc.call(methods::SchedulesList { task: None }).await;

    let task = |name: &str| tasks.iter().find(|task| task.name == name).unwrap();
    assert_eq!(task("noop").expected_seconds, Some(10));
    assert!(task("noop").last_run.is_some());
    assert_eq!(task("counts").expected_seconds, None, "four successes are too few");
    assert!(task("counts").last_run.is_some());
    assert_eq!(task("echo").paused.as_ref().map(|pause| pause.note.as_str()), Some("deploy"));
    assert_eq!(task("echo").last_run, None);
    assert!(task("expected_often").overdue);
    assert_eq!(tasks.iter().filter(|task| task.overdue).count(), 1);
    for name in ["noop", "counts", "echo", "expected_often", "sleeps"] {
        let single = rpc.call(methods::TasksGet { name: name.into() }).await;
        assert_eq!(
            &TaskView { recent_dates: Vec::new(), ..single },
            task(name),
            "the list and the single task agree, but for the dates only the single task reads"
        );
    }
    for view in &tasks {
        if schedules_before == schedules_after {
            let next = schedules_after.iter().filter(|schedule| schedule.task == view.name);
            assert_eq!(
                view.next_occurrence,
                next.filter_map(|schedule| schedule.next_occurrence).min(),
                "{}",
                view.name
            );
        }
    }

    let runs = rpc.call(methods::RunsList(RunsQuery::new().limit(200))).await.items;
    for queue in &queues {
        let waiting: Vec<&RunView> =
            runs.iter().filter(|run| run.queue == queue.name && run.status == RunStatus::Queued).collect();
        let mut because = std::collections::BTreeMap::new();
        for because_of in waiting.iter().filter_map(|run| run.queued_because) {
            *because.entry(because_of).or_insert(0) += 1;
        }
        assert_eq!(queue.queued, i64::try_from(waiting.len()).unwrap(), "{}", queue.name);
        assert_eq!(queue.queued_because, because, "{}", queue.name);
        assert_eq!(queue.longest_wait_seconds.is_some(), !waiting.is_empty(), "{}", queue.name);
    }
    let queue = |name: &str| queues.iter().find(|queue| queue.name == name).unwrap();
    assert_eq!((queue("default").queued, queue("default").running), (9, 3));
    assert_eq!(queue("default").workers.iter().map(|worker| worker.worker_id.as_str()).collect::<Vec<_>>(), ["w1"]);
    assert_eq!(queue("quick").paused.as_ref().map(|pause| pause.note.as_str()), Some("maintenance"));
    assert_eq!((queue("nobody_serves").queued, queue("nobody_serves").running), (1, 0));
}

#[tokio::test]
async fn a_queue_counts_every_queued_run_and_gives_reasons_for_the_500_that_waited_longest() {
    let database = Database::fresh().await;
    support::seed_queued(&database, "noop", 600).await;
    let rpc = local_rpc_without_worker(&database).await;

    let queues = rpc.call(methods::QueuesList {}).await;

    let default = queues.iter().find(|queue| queue.name == "default").unwrap();
    assert_eq!(default.queued, 600);
    assert_eq!(default.queued_because.values().sum::<i64>(), 500, "{:?}", default.queued_because);
}

/// A scheduled task that never ran is overdue once its expected wait has passed
/// since its schedule was first registered, in the tasks list and the single task alike.
#[tokio::test]
async fn the_tasks_list_marks_a_scheduled_task_that_never_ran_overdue() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let task = "expected_but_never_fires";
    assert!(!rpc.call(methods::TasksGet { name: task.into() }).await.overdue, "its schedule was registered just now");

    // Age registered_at by 25 hours so a scheduled 03:00 UTC occurrence has passed without a success.
    sqlx::query("UPDATE downbeat.schedule_state SET registered_at = registered_at - interval '25 hours'")
        .execute(&database.pool)
        .await
        .unwrap();
    let listed = rpc.call(methods::TasksList {}).await.into_iter().find(|view| view.name == task).unwrap();
    assert!(listed.overdue, "a scheduled occurrence passed since its schedule was registered");
    let single = rpc.call(methods::TasksGet { name: task.into() }).await;
    assert_eq!(
        TaskView { recent_dates: Vec::new(), ..single },
        listed,
        "the list and the single task agree, but for the dates only the single task reads"
    );
}

/// A list narrowed to some tasks is read as each task's newest runs, and one of every task as a walk back
/// through the history: both give the same runs in the same order, page by page, also where many ended at
/// the same moment.
#[tokio::test]
async fn both_forms_of_the_runs_list_page_alike() {
    let database = Database::fresh().await;
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    VALUES (gen_random_uuid(), 'basics', 'echo') RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, status, reason,
                                   started_at, finished_at, for_date, created_at)
         SELECT gen_random_uuid(), (ARRAY['echo', 'shout', 'may_fail', 'noop'])[1 + n % 4], 'default', 0, now(),
                CASE WHEN n % 5 = 0 THEN 'person' ELSE 'client' END, chain_id,
                (ARRAY['succeeded', 'failed', 'skipped'])[1 + n % 3], 'It ended.', now(),
                now() - interval '1 minute' * (n / 6), CURRENT_DATE, now()
           FROM c, generate_series(1, 60) AS n",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let rpc = local_rpc_without_worker(&database).await;
    let paged = async |query: RunsQuery| {
        let (mut runs, mut cursor): (Vec<RunView>, Option<String>) = (Vec::new(), None);
        loop {
            let asked = cursor.iter().fold(query.clone().limit(7), RunsQuery::cursor);
            let page = rpc.call(methods::RunsList(asked)).await;
            runs.extend(page.items);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return runs;
            }
        }
    };
    let ids = |runs: &[RunView], keep: &dyn Fn(&RunView) -> bool| {
        runs.iter().filter(|run| keep(run)).map(|run| run.run_id).collect::<Vec<_>>()
    };

    let every = paged(RunsQuery::new()).await;
    assert_eq!(every.len(), 60);
    let basics = paged(RunsQuery::new().pipeline("basics")).await;
    let in_basics = |run: &RunView| run.pipeline.as_deref() == Some("basics");
    assert!(basics.len() > 14 && basics.len() < 60, "{} runs, several pages of some", basics.len());
    assert_eq!(ids(&basics, &|_| true), ids(&every, &in_basics));
    let skipped = paged(RunsQuery::new().pipeline("basics").status(RunStatus::Skipped)).await;
    assert_eq!(ids(&skipped, &|_| true), ids(&every, &|run| in_basics(run) && run.status == RunStatus::Skipped));
    let failed = paged(RunsQuery::new().pipeline("basics").status(RunStatus::Failed)).await;
    assert_eq!(ids(&failed, &|_| true), ids(&every, &|run| in_basics(run) && run.status == RunStatus::Failed));
    let echoes = paged(RunsQuery::new().task("echo")).await;
    assert_eq!(ids(&echoes, &|_| true), ids(&every, &|run| run.task == "echo"));
}

/// The runs page finds in the database just the runs of which [`RunView::needs_attention`] says so.
#[tokio::test]
async fn the_database_and_the_client_agree_on_what_needs_attention() {
    let database = Database::fresh().await;
    for status in ["succeeded", "failed", "skipped", "cancelled", "expired"] {
        for case in 0..8_u8 {
            let is = |bit: u8| case & (1 << bit) != 0;
            // Only a run that succeeded is marked, and only an expired one expires quietly.
            let marked = status == "succeeded" && is(1);
            let expired_quietly = status == "expired" && is(1);
            let ended = Ended { warned: is(0), marked, expired_quietly, dry_run: is(2), ..Ended::new("echo", status) };
            ended_yesterday(&database.pool, ended).await;
        }
    }
    support::seed_queued(&database, "echo", 1).await;
    let rpc = local_rpc_without_worker(&database).await;
    let every = rpc.call(methods::RunsList(RunsQuery::new().limit(200))).await.items;
    assert_eq!(every.len(), 41);
    let mut expected: Vec<String> =
        every.iter().filter(|run| run.needs_attention()).map(|run| run.run_id.to_string()[28..].to_owned()).collect();
    let page = Console::new(&rpc.base).page("/runs?status=needs_attention").await;
    let mut shown = page.texts("run-link");
    expected.sort_unstable();
    shown.sort_unstable();
    assert!(!expected.is_empty() && shown.len() < 50, "all on one page");
    assert_eq!(shown, expected);
}
