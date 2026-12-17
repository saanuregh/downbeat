//! The RPC's pause rules: what a pause must say, the pauses resource, the pauses the lists show, an
//! ended pause that holds nothing, and the audit of pausing and resuming.

use crate::support;

use downbeat::rpc::types::{
    Done, ErrorCode, Page, PageRequest, PauseKind, PauseRequest, Preview, QueueView, QueuedBecause, TaskView,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::{Value, json};
use support::Database;
use support::rpc::{LOCAL, local_rpc, local_rpc_without_worker, pause, refusal, resume};

/// Every kind of pause, and the name each test pauses.
const TARGETS: [(PauseKind, Option<&str>); 4] = [
    (PauseKind::Schedule, Some("report")),
    (PauseKind::Task, Some("echo")),
    (PauseKind::Queue, Some("default")),
    (PauseKind::All, None),
];

fn maintenance() -> PauseRequest {
    PauseRequest::new("maintenance").until_resumed()
}

async fn pause_rows(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(&database.pool).await.unwrap()
}

#[tokio::test]
async fn a_pause_without_a_note_an_end_or_a_name_is_refused() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let past = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let refused = [
        PauseRequest::new("").until_resumed(),
        PauseRequest::new("   ").until_resumed(),
        PauseRequest::new("maintenance").until(past),
        PauseRequest::new("neither an end nor until resumed"),
    ];
    for (kind, name) in TARGETS {
        for request in &refused {
            let error = rpc.refused(pause(kind, name, request.clone())).await;
            assert_eq!(
                refusal(&error),
                (Code::InvalidParams, Some(ErrorCode::BadRequest)),
                "{kind:?} {name:?} {request:?}: {error}"
            );
        }
    }
    let unnamed = rpc.refused(resume(PauseKind::Task, None)).await;
    assert_eq!(refusal(&unnamed).0, Code::InvalidParams, "{unnamed}");
    assert_eq!(pause_rows(&database).await, 0);
}

#[tokio::test]
async fn pauses_are_one_resource() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let list = |limit, cursor| Request::PausesList { page: PageRequest { limit, cursor } };

    for (kind, name) in TARGETS {
        let name = name.map(String::from);
        let previewed: Preview =
            rpc.call(Request::PausesAdd { kind, name, request: maintenance(), preview: true }).await;
        assert!(!previewed.effects.is_empty(), "{kind:?}: a preview says what it would do");
    }
    let previewed_only: Page<Value> = rpc.call(list(None, None)).await;
    assert!(previewed_only.items.is_empty(), "a preview pauses nothing");

    for (kind, name) in TARGETS {
        let _: Done = rpc.call(pause(kind, name, maintenance())).await;
    }
    let first: Page<Value> = rpc.call(list(Some(3), None)).await;
    let cursor = first.next_cursor.clone().expect("a second page");
    let second: Page<Value> = rpc.call(list(Some(3), Some(cursor))).await;
    assert_eq!(second.next_cursor, None);
    let everything = &first.items[0];
    assert_eq!(
        (&everything["kind"], &everything["pause"]["paused_by"]),
        (&json!("all"), &json!(LOCAL)),
        "it comes first"
    );
    let mut every_pause: Vec<(String, String, String)> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|item| {
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            (text(&item["kind"]), text(&item["name"]), text(&item["pause"]["note"]))
        })
        .collect();
    every_pause.sort();
    let note = || "maintenance".to_owned();
    assert_eq!(
        every_pause,
        [
            ("all".to_owned(), "all".to_owned(), note()),
            ("queue".to_owned(), "default".to_owned(), note()),
            ("schedule".to_owned(), "report".to_owned(), note()),
            ("task".to_owned(), "echo".to_owned(), note()),
        ]
    );

    for (kind, name) in TARGETS {
        let _: Done = rpc.call(resume(kind, name)).await;
        let again = rpc.refused(resume(kind, name)).await;
        assert_eq!(refusal(&again), (Code::Application, Some(ErrorCode::Conflict)), "{kind:?} again: {again}");
    }
    let after_resuming: Page<Value> = rpc.call(list(None, None)).await;
    assert!(after_resuming.items.is_empty(), "every pause was lifted: {after_resuming:?}");
    let unknown_kind = r#"{"jsonrpc":"2.0","id":1,"method":"pauses.add","params":
        {"kind":"everything","name":"echo","request":{"note":"maintenance","until_resumed":true}}}"#;
    let (_, answer) = rpc.post_as_caller(unknown_kind).await;
    assert_eq!(answer["error"]["code"], -32_602, "an unknown kind: {answer}");
}

#[tokio::test]
async fn the_tasks_and_queues_lists_show_their_pauses() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let held = |note: &str| PauseRequest::new(note).until_resumed();
    let _: Done = rpc.call(pause(PauseKind::Task, Some("echo"), held("task held"))).await;
    let _: Done = rpc.call(pause(PauseKind::Queue, Some("default"), held("queue held"))).await;

    let tasks: Vec<TaskView> = rpc.call(Request::TasksList {}).await;
    let queues: Vec<QueueView> = rpc.call(Request::QueuesList {}).await;

    let task_note = |name: &str| {
        let task = tasks.iter().find(|task| task.name == name).unwrap();
        task.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(task_note("echo").as_deref(), Some("task held"));
    assert_eq!(task_note("panics"), None, "another task is not paused");
    assert_eq!(rpc.task("echo").await.paused, tasks.iter().find(|task| task.name == "echo").unwrap().paused);
    let queue_note = |name: &str| {
        let queue = queues.iter().find(|queue| queue.name == name).unwrap();
        queue.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(queue_note("default").as_deref(), Some("queue held"));
    assert!(queues.iter().filter(|queue| queue.name != "default").all(|queue| queue.paused.is_none()), "{queues:?}");
}

#[tokio::test]
async fn pausing_and_resuming_a_queue_and_a_schedule_is_audited() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let admin = &rpc.client;
    let pause = PauseRequest::new("testing").until_resumed();

    for (kind, name) in [(PauseKind::Queue, "default"), (PauseKind::Schedule, "report")] {
        let name = Some(name.to_owned());
        let request = pause.clone();
        let put = Request::PausesAdd { kind, name: name.clone(), request, preview: false };
        admin.call_as::<Done>(put).await.unwrap();
        admin.call_as::<Done>(Request::PausesRemove { kind, name }).await.unwrap();
    }

    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT actor, action, detail->>'kind', schedule FROM downbeat.audit WHERE action <> 'event' ORDER BY audit_id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    let row = |action: &str, kind: &str, schedule: Option<&str>| {
        ("local".to_owned(), action.to_owned(), kind.to_owned(), schedule.map(str::to_owned))
    };
    assert_eq!(
        rows,
        vec![
            row("pause", "queue", None),
            row("resume", "queue", None),
            row("pause", "schedule", Some("report")),
            row("resume", "schedule", Some("report")),
        ]
    );
}

// A pause whose `until` has passed is no longer active.
#[tokio::test]
async fn a_pause_whose_until_has_passed_neither_holds_a_queued_run_nor_stops_a_claim() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let run = rpc.start("echo", &Text { text: "after the pause".into() }).send().await.unwrap().run_id();
    for (kind, name) in [("task", "echo"), ("queue", "default"), ("all", "all")] {
        sqlx::query(
            "INSERT INTO downbeat.pause (kind, name, until, paused_by, note)
             VALUES ($1, $2, now() - interval '1 minute', 'test', 'ended a minute ago')",
        )
        .bind(kind)
        .bind(name)
        .execute(&database.pool)
        .await
        .unwrap();
    }

    let because = rpc.run(run).await.queued_because;
    assert_eq!(because, Some(QueuedBecause::NoFreeWorker), "an ended pause is not reported");
    let tasks = vec!["echo".to_owned()];
    let claimed = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap();
    assert_eq!(claimed.map(|(id, _)| id), Some(run), "an ended pause does not stop the claim");
}

#[tokio::test]
async fn resuming_a_pause_that_has_ended_is_a_conflict() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note)
         VALUES ('task', 'echo', now() - interval '1 minute', 'someone', 'over')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let refused = rpc.refused(Request::PausesRemove { kind: PauseKind::Task, name: Some("echo".into()) }).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
}

#[tokio::test]
async fn a_server_warns_once_at_start_about_pauses_overrides_and_queued_runs_of_names_it_does_not_have() {
    let database = Database::fresh().await;
    for statement in [
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES
             ('task', 'renamed_away', 'test', 'n'), ('task', 'echo', 'test', 'n'), ('schedule', 'gone_daily', 'test', 'n')",
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ('gone_weekly', CURRENT_DATE + 1, 'n', 'test')",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    support::seed_queued(&database, "old_report", 2).await;

    let server = support::App::logging(&database, &["server"], ScheduleGroup::Base);
    server.wait_until_logged("server started").await;
    let expected = "the database holds a pause of task renamed_away, a pause of schedule gone_daily, an override of \
                    schedule gone_weekly, a queued run of task old_report, which name tasks or schedules this build \
                    does not have. A newer build running beside this one may have them";
    server.wait_until_logged(expected).await;
    let log = server.stop_and_read_log();
    assert_eq!(log.matches("which name tasks or schedules").count(), 1, "one warning: {log}");
    assert!(!log.contains("task echo"), "a task this build has is not listed: {log}");
}
