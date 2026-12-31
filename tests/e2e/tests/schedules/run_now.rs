//! Running a schedule now (`schedules.run_now`): the task starts with the schedule's input, for a
//! dated task for the date its rule gives an occurrence now, the run names the schedule, a rule
//! that skips refuses it, and the start follows the same rules as any other.

use crate::support;

use downbeat::rpc::types::{
    AuditEntry, Done, ErrorCode, OverrideRequest, Page, PageRequest, PauseKind, Preview, RunsQuery, StartRequest,
    Started,
};
use downbeat::rpc::{Code, Previewable, methods};
use downbeat_e2e::{ScheduleGroup, Text};
use jiff::civil::Date;
use serde_json::json;
use support::rpc::{Rpc, input, local_rpc_in, refusal, refusal_message, run_now_call};
use support::{Database, utc_today};

/// What running `schedule` now would do, starting nothing.
async fn preview_run_now(rpc: &Rpc, schedule: &str) -> Preview {
    let request = StartRequest::default();
    rpc.preview(methods::SchedulesRunNow { name: schedule.into(), request, idempotency_key: None }).await
}

/// Runs `schedule` now with this idempotency key.
async fn run_now_once(rpc: &Rpc, schedule: &str, key: &str) -> Started {
    let request = StartRequest::default();
    let call = methods::SchedulesRunNow { name: schedule.into(), request, idempotency_key: Some(key.into()) };
    rpc.call(call).await
}

/// The date a run is for, read from the tables (the run may already have ended) until the run's
/// view shows it.
async fn for_date(database: &Database, run: uuid::Uuid) -> Option<Date> {
    let day: Option<jiff_sqlx::Date> =
        sqlx::query_scalar("SELECT for_date FROM downbeat.run WHERE run_id = $1 LIMIT 1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    day.map(jiff_sqlx::Date::to_jiff)
}

/// For a task that has every date. One that does not have today's runs for its latest date, below.
#[tokio::test]
async fn a_schedule_runs_now_for_today() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let before = utc_today();
    let run = rpc.run_now("ticks_at_midnight", StartRequest::default()).await.run_id();
    let after = utc_today();

    let view = rpc.call(methods::RunsGet { id: run }).await;
    assert_eq!(view.task, "ticks_at_midnight");
    // Today's date, which may have changed during the call at midnight.
    let date = for_date(&database, run).await;
    assert!([Some(before), Some(after)].contains(&date), "{date:?}");
    assert_eq!(view.schedule.as_deref(), Some("ticks_at_midnight"));
    assert_eq!(view.started_by.as_str(), "client");
    let audit: Page<AuditEntry> = rpc.call(methods::AuditList { page: PageRequest::new() }).await;
    let entry = audit.items.iter().find(|entry| entry.run_id == Some(run)).expect("the start is audited");
    assert_eq!(entry.schedule.as_deref(), Some("ticks_at_midnight"));

    let other_day = downbeat::date!("2030-01-31");
    let typed = rpc
        .start_task_with("ticks_at_midnight", input(Text { text: "typed".into() }).for_date(other_day))
        .await
        .run_id();
    assert_eq!(rpc.call(methods::RunsGet { id: typed }).await.schedule, None, "a task start names no schedule");
}

#[tokio::test]
async fn a_dated_task_s_schedule_run_now_on_a_date_it_does_not_have_is_for_its_latest_date() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let preview = preview_run_now(&rpc, "yesterday_at_most").await;
    let yesterday = utc_today().yesterday().unwrap();
    let run = rpc.run_now("yesterday_at_most", StartRequest::default()).await.run_id();

    assert_eq!(for_date(&database, run).await, Some(yesterday), "today is not one of the task's dates");
    assert!(
        preview.effects.iter().any(|effect| effect.contains(&yesterday.to_string())),
        "the preview names the date: {:?}",
        preview.effects
    );
}

#[tokio::test]
async fn an_input_the_schedule_builds_is_read_as_firing_reads_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let started = rpc.client.call(run_now_call("takes_lopsided", StartRequest::default())).await;

    assert!(started.is_ok(), "a field the decoder does not read back is not the caller's mistake: {started:?}");
}

#[tokio::test]
async fn an_idempotency_key_is_scoped_to_the_schedule() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    rpc.pause_until_resumed(PauseKind::Task, "never_on_the_clock", "keep it queued").await;

    let first = run_now_once(&rpc, "never_on_the_clock_never_fires", "2026-12-01").await;
    let second = run_now_once(&rpc, "never_on_the_clock_all_day_every", "2026-12-01").await;

    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(
        second,
        Started::Joined(first.run_id()),
        "the same work joins; it is not a repeat of the other schedule"
    );
}

#[tokio::test]
async fn a_run_now_sent_again_with_its_key_answers_the_first_run_after_the_rule_turned_off() {
    const SCHEDULE: &str = "on_the_clock_until_told_off";
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let first = run_now_once(&rpc, SCHEDULE, "k").await;
    assert!(matches!(first, Started::New(_)), "{first:?}");
    std::fs::write(rpc.app.finished_dir.join("off"), "").unwrap();

    let refused = rpc.refused(run_now_call(SCHEDULE, StartRequest::default())).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
    assert_eq!(run_now_once(&rpc, SCHEDULE, "k").await, Started::Repeated(first.run_id()));
}

#[tokio::test]
async fn the_preview_says_when_the_schedule_is_paused() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    rpc.pause_until_resumed(PauseKind::Schedule, "fails_on_its_day", "not today").await;

    let preview = preview_run_now(&rpc, "fails_on_its_day").await;

    let effects = preview.effects.join("\n");
    assert!(effects.contains("This schedule is paused; running it now does not resume it."), "{effects}");
}

#[tokio::test]
async fn a_second_run_now_joins_the_queued_one() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    rpc.pause_until_resumed(PauseKind::Task, "fails_on_its_day", "keep it queued").await;

    let first = rpc.run_now("fails_on_its_day", StartRequest::default()).await;
    let second = rpc.run_now("fails_on_its_day", StartRequest::default()).await;

    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(second, Started::Joined(first.run_id()));
}

#[tokio::test]
async fn an_input_or_an_unknown_schedule_is_refused() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let with_input = rpc.refused(run_now_call("fails_on_its_day", StartRequest::new(json!("2030-01-31")))).await;
    assert_eq!(refusal(&with_input), (Code::Application, Some(ErrorCode::BadInput)), "{with_input}");

    let unknown = rpc.refused(run_now_call("no_such_schedule", StartRequest::default())).await;
    assert_eq!(refusal(&unknown), (Code::Application, Some(ErrorCode::NotFound)), "{unknown}");
}

#[tokio::test]
async fn the_preview_shows_the_date_and_a_day_off() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    // Tomorrow too, in case midnight passes before the preview reads the date.
    let today = utc_today();
    let tomorrow = today.tomorrow().unwrap();
    for date in [today, tomorrow] {
        let off = OverrideRequest::new(["ticks_at_midnight"], date, "a holiday");
        let _: Done = rpc.call(methods::OverridesAdd { request: off }).await;
    }

    let preview = preview_run_now(&rpc, "ticks_at_midnight").await;

    let effects = preview.effects.join("\n");
    let date = |date| format!("Would run ticks_at_midnight for {date}.");
    assert!(effects.contains(&date(today)) || effects.contains(&date(tomorrow)), "{effects}");
    assert!(effects.contains("Today is off for this schedule: a holiday"), "{effects}");
    let runs = rpc.call(methods::RunsList(RunsQuery::default().task("ticks_at_midnight"))).await;
    assert!(runs.items.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn a_rule_that_panics_is_refused() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Firing).await;

    let refused = rpc.refused(run_now_call("on_the_clock_rule_panics", StartRequest::default())).await;

    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::RuleFailed)), "{refused}");
    assert!(refusal_message(&refused).contains("on_the_clock_rule_panics"), "{refused}");
}

#[tokio::test]
async fn a_rule_that_skips_refuses_run_now_and_its_preview_with_the_reason() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let refused = rpc.refused(run_now_call("never_on_the_clock_rule_always_skips", StartRequest::default())).await;
    let call = methods::SchedulesRunNow {
        name: "never_on_the_clock_rule_always_skips".into(),
        request: StartRequest::default(),
        idempotency_key: None,
    };
    let previewed = rpc.refused(call.into_preview()).await;

    for refused in [refused, previewed] {
        assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
        let message = refusal_message(&refused);
        assert!(message.contains("is not one of never_its_day"), "{refused}");
        assert!(message.contains("start the task itself"), "{refused}");
    }
    let runs = rpc.call(methods::RunsList(RunsQuery::default().task("never_on_the_clock"))).await;
    assert!(runs.items.is_empty(), "nothing started");
}

// Every date is a special day of `special_on_the_31st`'s schedule, so today is one: Run now
// starts its task, as on any other day.
#[tokio::test]
async fn run_now_works_on_a_special_day() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let run = rpc.run_now("special_on_the_31st", StartRequest::default()).await.run_id();

    let view = rpc.call(methods::RunsGet { id: run }).await;
    assert_eq!(view.task, "special_on_the_31st");
    assert_eq!(view.schedule.as_deref(), Some("special_on_the_31st"));
}

#[tokio::test]
async fn a_schedule_shows_the_input_run_now_would_take() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let schedules = rpc.call(methods::SchedulesList { task: None }).await;
    let input_now = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap().input_now.clone();

    assert_eq!(input_now("takes_a_day_on_a_date"), Some(json!("2030-01-07")));
    assert_eq!(input_now("fails_on_its_day"), None, "a dated task's schedule gives a date, not an input");
    assert_eq!(
        input_now("reads_a_market_reads_bse"),
        Some(json!({ "market": "bse", "compare_with": null, "holidays_of": ["nse"] }))
    );
    assert_eq!(input_now("never_on_the_clock_all_day_every"), None, "a schedule without an input");
    assert_eq!(
        input_now("takes_lopsided"),
        Some(json!({ "inner": { "kept": "a", "written_only": "" } })),
        "read as the task's input type reads it, as Run now reads it"
    );
}
