//! A product's view of the API: tasks, their program steps and pipelines compile as a product writes
//! them, and task functions can be tested directly. What `#[derive(TaskData)]` publishes and compares
//! is in `task_data.rs`.

use downbeat::prelude::*;
use downbeat::testing::TestRun;
use serde::{Deserialize, Serialize};

const HEAVY: Queue = Queue::named("heavy");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct TradingDay(Date);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Archive {
    day: TradingDay,
    sha256: String,
    count: usize,
    #[task_data(not_compared)]
    fetched_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Candles {
    day: TradingDay,
    rows: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
pub(crate) struct OhlcInput {
    date: Date,
    broker_id: u32,
}

/// The definition's state: what its tasks share, built once in each process that needs it.
struct Market {
    exchange: Exchange,
}

struct Exchange {
    files: Vec<String>,
}

#[task]
async fn bhav_archive(run: Run, date: ForDate, market: &Market) -> TaskResult<Archive> {
    let day = TradingDay(*date);
    let exchange = &market.exchange;
    run.progress("downloading");
    if exchange.files.is_empty() {
        return skip("the exchange has not published yet");
    }
    if exchange.files.iter().any(String::is_empty) {
        run.warn("the exchange listed an empty file; it is left out");
    }
    Ok(Archive { day, sha256: exchange.files.join(","), count: exchange.files.len(), fetched_at: "now".into() })
}

#[task]
async fn bhav_candles(_run: Run, archive: Archive) -> TaskResult<Candles> {
    Ok(Candles { day: archive.day, rows: archive.count as u64 * 100 })
}

#[task]
async fn eod_report(_run: Run, input: OhlcInput) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

#[task]
async fn snapshot_candles(_run: Run, day: TradingDay) -> TaskResult<Candles> {
    Ok(Candles { day, rows: 1 })
}

#[task]
async fn token_refresh(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn day_report(_run: Run, (archive, candles): (Archive, Candles)) -> TaskResult<()> {
    let _ = (archive, candles);
    Ok(())
}

#[task]
async fn eod_ohlc(run: Run, input: OhlcInput) -> TaskResult<()> {
    run.run_program(
        Program::new("./compute")
            .args(["eod-ohlc", "--date"])
            .arg(input.date)
            .env("BROKER_ID", input.broker_id)
            .pass_env(["DATABASE_URL"]),
    )
    .await
}

fn nse_dates(date: Date) -> bool {
    date.weekday() != Weekday::Sunday
}

fn has_files(archive: &Archive) -> bool {
    archive.count > 0
}

fn is_signed(archive: &Archive) -> bool {
    !archive.sha256.is_empty()
}

#[allow(clippy::needless_pass_by_value, reason = "a .map function takes what the parents handed over by value")]
fn first_broker_ohlc(archive: Archive) -> OhlcInput {
    OhlcInput { date: archive.day.0, broker_id: 1 }
}

fn second_broker_ohlc((archive, _): (Archive, Candles)) -> OhlcInput {
    OhlcInput { date: archive.day.0, broker_id: 2 }
}

fn end_of_day(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(bhav_archive)
        .retries(2)
        .retry_after(30.seconds()..=10.minutes())
        .schedule(every(30.minutes()))
        .schedule(daily_at(time!("07:30")).label("morning"))
        .schedule(daily_at(time!("19:00")).label("evening").on(every_day));
    pipeline
        .task(bhav_candles)
        .accepts(has_files)
        .queue(HEAVY)
        .timeout(3.hours())
        .after(bhav_archive.when(is_signed).when_changed());
    pipeline.task(snapshot_candles);
    pipeline.task(eod_ohlc).queue(HEAVY).timeout(2.hours()).after(bhav_archive.map(first_broker_ohlc));
    pipeline
        .task(eod_report)
        .one_at_a_time_per("broker_id")
        .retries(2)
        .retry_on([Failure::Error, Failure::Timeout])
        .after((bhav_archive, bhav_candles).map(second_broker_ohlc));
    pipeline.task(day_report).after((bhav_archive, bhav_candles));
}

/// A dated task: it works for one date, and takes a broker as its other input.
#[task]
async fn broker_statement(_run: Run, date: ForDate, broker_id: u32) -> TaskResult<String> {
    Ok(format!("broker {broker_id} on {date}"))
}

/// A dated task that runs a program, run for the latest date only.
#[task]
async fn export_statement(run: Run, date: ForDate, broker_id: u32) -> TaskResult<()> {
    run.run_program(Program::new("/bin/export").arg(broker_id).arg(date)).await
}

/// True on every date, for a schedule of a task of either date kind.
fn every_day(_date: Date) -> bool {
    true
}

fn pre_market(pipeline: &mut Pipeline<Market>, refresh_at: Time) {
    pipeline
        .task(token_refresh)
        .queue(HEAVY)
        .keep_chains_at_most(20)
        .schedule(daily_at(refresh_at))
        .schedule(daily_at(time!("12:00")).label("noon").on(every_day))
        .schedule(every(6.hours()).label("often").on(every_day))
        .schedule(daily_at(time!("17:00")).label("at_close"))
        .schedule(daily_at([time!("17:05"), time!("18:05")]).label("after_close"));
    pipeline
        .task(broker_statement)
        .dates(nse_dates)
        .schedule(daily_at(time!("07:00")).with_input(7).for_previous_date())
        .needs(broker_dates.done_on_same_date());
    pipeline.task(export_statement).latest_date_only().after(broker_statement.with_input(7));
    pipeline.task(broker_dates);
}

#[task]
async fn broker_dates(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

#[task]
async fn archive_nse_quotes(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

#[task]
async fn confirm_nse_quote_archive(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn nse_trading_days(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// A local time in the definition's zone.
fn an_hour_after_nse_close(date: Date) -> civil::DateTime {
    date.to_datetime(time!("16:30"))
}

/// An instant; `None` on a date the exchange has no close, which sets no bound.
fn nse_close(date: Date) -> Option<Timestamp> {
    nse_trading_days(date).then(|| downbeat::time::at(date, time!("10:00"), "UTC"))
}

/// An instant: 18:30 in Kolkata.
fn shared_archive_deadline(date: Date) -> Timestamp {
    downbeat::time::at(date, time!("13:00"), "UTC")
}

fn archives(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(archive_nse_quotes)
        .queue(HEAVY)
        .timeout(10.minutes())
        .retries(1)
        .retry_after(60.minutes())
        .if_not_ready_wait(60.minutes())
        .dates(nse_trading_days)
        .not_before(an_hour_after_nse_close)
        .start_within(6.hours())
        .schedule(daily_at(time!("17:00")).unless_already_done());
    pipeline
        .task(confirm_nse_quote_archive)
        .timeout(2.minutes())
        .if_not_ready_wait(5.minutes())
        .dates(nse_trading_days)
        .not_before(nse_close)
        .start_by(shared_archive_deadline)
        .finish_by(shared_archive_deadline)
        .after(archive_nse_quotes);
}

fn definition() -> Definition<Market> {
    definition_refreshing_at(time!("07:33"))
}

/// The definition, with the token refreshed at this time: a value its pipeline captures.
fn definition_refreshing_at(refresh_at: Time) -> Definition<Market> {
    Definition::with_state("Asia/Kolkata", || async { Market { exchange: Exchange { files: vec!["a".into()] } } })
        .pipeline("end_of_day", end_of_day)
        .pipeline("pre_market", move |pipeline| pre_market(pipeline, refresh_at))
        .pipeline("archives", archives)
        // A callback that cannot fail returns nothing; one that can returns a `Result`.
        .on_event(|delivery: downbeat::EventDelivery| async move {
            let _ = delivery.event;
        })
}

#[test]
fn the_definition_is_described_without_problems() {
    downbeat::testing::check(definition()).unwrap();
}

#[test]
fn an_entry_names_its_dates_rule_and_its_time_functions() {
    let printed = downbeat::testing::check(definition()).unwrap().pipelines;
    let archive = "    for dates by nse_trading_days\n    not before an_hour_after_nse_close\n";
    assert!(printed.contains(archive), "{printed}");
    let confirm =
        "    not before nse_close\n    start by shared_archive_deadline\n    finish by shared_archive_deadline\n";
    assert!(printed.contains(confirm), "{printed}");
}

#[test]
fn a_link_is_described_with_its_words() {
    let printed = downbeat::testing::check(definition()).unwrap().pipelines;
    for line in [
        "  bhav_candles\n    after bhav_archive when is_signed, when changed\n",
        "  eod_ohlc\n    after bhav_archive, mapped by first_broker_ohlc\n",
        "  eod_report\n    after bhav_archive and bhav_candles, mapped by second_broker_ohlc\n",
        "  export_statement\n    after broker_statement, with input 7\n",
    ] {
        assert!(printed.contains(line), "missing {line:?} in\n{printed}");
    }
}

#[test]
fn a_pipeline_closure_uses_what_it_captures() {
    let schedules = downbeat::testing::Schedules::of(definition_refreshing_at(time!("06:15"))).unwrap();
    let day = downbeat::date!("2026-11-20");
    let times: Vec<_> =
        schedules.on("token_refresh", day).unwrap().iter().map(downbeat::testing::Occurrence::local).collect();
    assert_eq!(times, [day.at(6, 15, 0, 0)]);
}

#[test]
fn an_on_event_closure_may_capture_values() {
    let alerts_channel = String::from("#markets");
    let mut definition = definition();
    definition = definition.on_event(move |delivery: downbeat::EventDelivery| {
        let channel = alerts_channel.clone();
        async move {
            let _ = (channel, delivery.event);
        }
    });
    downbeat::testing::check(definition).unwrap();
}

#[tokio::test]
async fn a_task_function_can_be_called_directly() {
    let day = downbeat::date!("2026-11-20");
    let run = TestRun::new(bhav_archive).for_date(day).with_state(Market { exchange: Exchange { files: vec![] } });
    let outcome = bhav_archive.test(&run).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has not published yet".into()));
    assert_eq!(run.progress_lines(), ["downloading"]);
}

#[tokio::test]
async fn a_test_run_records_what_the_function_warned_about() {
    let day = downbeat::date!("2026-11-20");
    let run = TestRun::new(bhav_archive)
        .for_date(day)
        .with_state(Market { exchange: Exchange { files: vec!["a".into(), String::new()] } });
    let outcome = bhav_archive.test(&run).await;
    assert!(matches!(outcome, Outcome::Succeeded(_)), "a run that warns still succeeds: {outcome:?}");
    assert_eq!(run.warnings(), ["the exchange listed an empty file; it is left out"]);
}

#[task]
async fn reports_its_attempt(run: Run) -> TaskResult<()> {
    run.progress(format!("attempt {}", run.attempt()));
    Ok(())
}

#[tokio::test]
async fn a_run_counts_its_attempts_from_one() {
    let first = TestRun::new(reports_its_attempt);
    reports_its_attempt.test(&first).await;
    let third = TestRun::new(reports_its_attempt).attempt(3);
    reports_its_attempt.test(&third).await;
    assert_eq!(first.progress_lines(), ["attempt 1"]);
    assert_eq!(third.progress_lines(), ["attempt 3"]);
}

#[test]
fn a_finished_run_can_be_made_up_for_a_callback_test() {
    let mut run = downbeat::RunView::for_test("bhav_archive", RunStatus::Failed);
    run.failed_because = Some(FailedBecause::Timeout);
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.started_by, downbeat::StartedBy::Client);
    assert_eq!(run.task, "bhav_archive");
    assert!(
        matches!(downbeat::Event::Finished(run), downbeat::Event::Finished(finished) if finished.task == "bhav_archive")
    );
}

#[test]
fn limits_come_from_the_pipeline_entry() {
    // The pipeline entry's setters write the task's limits, which check prints under the task.
    let printed = downbeat::testing::check(definition()).unwrap().pipelines;
    let bhav_candles_tail = "    queue heavy\n    timeout 3h\n    then: eod_report and day_report (with bhav_archive)\n  snapshot_candles\n";
    assert!(printed.contains(bhav_candles_tail), "{printed}");
    assert!(printed.contains("    queue heavy\n    keep at most 20 chains\n"), "{printed}");
}

#[tokio::test]
async fn a_test_run_describes_the_program_a_task_runs() {
    let input = OhlcInput { date: downbeat::date!("2026-11-20"), broker_id: 7 };
    let run = TestRun::new(eod_ohlc).program_ending(Outcome::Succeeded(()));
    assert_eq!(eod_ohlc.test(&run, input).await, Outcome::Succeeded(()));
    let [program] = &run.programs()[..] else { panic!("one program: {:?}", run.programs()) };
    assert_eq!(program.program(), "./compute");
    assert_eq!(program.args(), ["eod-ohlc", "--date", "2026-11-20"]);
    assert_eq!(program.env()["BROKER_ID"], "7");
    assert_eq!(program.pass_env(), ["DATABASE_URL"]);
    assert_eq!(program.dir(), None);
}

#[test]
fn not_compared_fields_do_not_change_identity() {
    let day = TradingDay(downbeat::date!("2026-11-20"));
    let a = Archive { day, sha256: "x".into(), count: 1, fetched_at: "t1".into() };
    let b = Archive { fetched_at: "t2".into(), ..a.clone() };
    assert_eq!(a.identity(), b.identity());
}

#[tokio::test]
async fn a_dated_task_is_tested_on_a_date() {
    let day = downbeat::date!("2026-11-20");
    let outcome = broker_statement.test(&TestRun::new(broker_statement).for_date(day), 7).await;
    assert_eq!(outcome, Outcome::Succeeded("broker 7 on 2026-11-20".into()));
}

#[tokio::test]
async fn a_dated_task_runs_its_program_for_its_date() {
    let day = downbeat::date!("2026-11-20");
    let run = TestRun::new(export_statement).for_date(day).program_ending(Outcome::Succeeded(()));
    assert_eq!(export_statement.test(&run, 7).await, Outcome::Succeeded(()));
    assert_eq!(run.programs()[0].args(), ["7", "2026-11-20"]);
}

#[test]
fn the_schedule_test_kit_says_which_date_a_run_is_for() {
    let schedules = downbeat::testing::Schedules::of(definition()).unwrap();
    let monday = downbeat::date!("2026-11-23");

    let morning = schedules.on("broker_statement", monday).unwrap();
    let date = schedules.date_for("broker_statement", &morning[0]).unwrap();
    assert_eq!(date, Some(date!("2026-11-21")), "the valid date before Monday: Sunday is off");

    let archive = schedules.on("bhav_archive_morning", monday).unwrap();
    assert_eq!(
        schedules.date_for("bhav_archive_morning", &archive[0]).unwrap(),
        Some(monday),
        "with no rule, the occurrence's date"
    );
    let refresh = schedules.on("token_refresh", monday).unwrap();
    assert_eq!(
        schedules.date_for("token_refresh", &refresh[0]).unwrap(),
        Some(monday),
        "a task whose function takes no date has one too"
    );
}

#[test]
fn daily_at_takes_one_time_or_a_list() {
    let schedules = downbeat::testing::Schedules::of(definition()).unwrap();
    let monday = downbeat::date!("2026-11-23");
    let local_times = |schedule: &str| -> Vec<String> {
        schedules.on(schedule, monday).unwrap().iter().map(|o| o.local().strftime("%H:%M").to_string()).collect()
    };

    assert_eq!(local_times("token_refresh_at_close"), ["17:00"]);
    assert_eq!(local_times("token_refresh_after_close"), ["17:05", "18:05"]);
}

#[test]
fn a_definition_is_one_expression() {
    let definition = Definition::new("UTC")
        .settings(Settings { poll: 2.seconds(), ..Settings::DEFAULT })
        .migrations(downbeat::Migrations::Manual)
        .pipeline("maintenance", |pipeline| {
            pipeline.task(token_refresh).schedule(daily_at(time!("06:00")));
        })
        .on_event(|_delivery: downbeat::EventDelivery| async {})
        .log_link("https://logs.example/{run_id}")
        .pass_env(["PATH"])
        .pass_secret_env(["API_TOKEN"]);
    assert_eq!(format!("{definition:?}"), r#"Definition { zone: "UTC", state: "()", pipelines: ["maintenance"], .. }"#);
    downbeat::testing::check(definition).unwrap();
}

#[task]
async fn read_limit(_run: Run, limit: &u32) -> TaskResult<u32> {
    Ok(*limit)
}

/// Runs `read_limit` once in `simulator` and returns the run's status and reason.
async fn run_read_limit(simulator: &mut downbeat::testing::Simulator) -> (RunStatus, String) {
    let run_id = simulator.start(read_limit, ()).await.unwrap().run_id();
    simulator.run_until_idle().await;
    let run = simulator.run(run_id).unwrap();
    (run.status, run.reason)
}

#[tokio::test]
async fn with_state_takes_a_state_or_a_result_of_one() {
    let start = downbeat::date!("2026-11-23").to_datetime(time!("09:00"));
    let in_the_pipeline = |pipeline: &mut Pipeline<u32>| {
        pipeline.task(read_limit).retries(0);
    };

    let limit = 7_u32;
    let returns_the_state = Definition::with_state("UTC", move || async move { limit }).pipeline("p", in_the_pipeline);
    let mut simulator = downbeat::testing::Simulator::of(returns_the_state, start).unwrap();
    assert_eq!(run_read_limit(&mut simulator).await.0, RunStatus::Succeeded);

    let builds = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = std::sync::Arc::clone(&builds);
    let returns_a_result = Definition::with_state("UTC", move || {
        let first = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
        async move { if first { Err("the database is down") } else { Ok(limit) } }
    })
    .pipeline("p", in_the_pipeline);
    let mut simulator = downbeat::testing::Simulator::of(returns_a_result, start).unwrap();
    assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 0, "building the simulator does not build the state");
    let (status, reason) = run_read_limit(&mut simulator).await;
    assert_eq!(status, RunStatus::Failed);
    assert!(reason.contains("the database is down"), "{reason:?}");
    assert_eq!(run_read_limit(&mut simulator).await.0, RunStatus::Succeeded, "the next call builds it again");
    assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 2);
}
