//! A product's view of the API: jobs, commands and pipelines compile as the design writes them,
//! and job functions can be tested directly.

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JobData)]
struct TradingDay(NaiveDate);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Archive {
    day: TradingDay,
    sha256: String,
    count: usize,
    #[job_data(not_compared)]
    fetched_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Candles {
    day: TradingDay,
    rows: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
pub(crate) struct OhlcInput {
    date: NaiveDate,
    broker_id: u32,
}

struct Exchange {
    files: Vec<String>,
}

#[job(attempts = 3, backoff = 30.seconds()..=10.minutes())]
async fn bhav_archive(run: Run, day: TradingDay, exchange: &Exchange) -> JobResult<Archive> {
    run.progress("downloading");
    if exchange.files.is_empty() {
        return skip("the exchange has not published yet");
    }
    Ok(Archive { day, sha256: exchange.files.join(","), count: exchange.files.len(), fetched_at: "now".into() })
}

/// A product-defined preset: a long job on the `heavy` queue.
const HEAVY: downbeat::Policy =
    downbeat::Policy { queue: "heavy", timeout: std::time::Duration::from_hours(2), ..downbeat::Policy::DEFAULT };

#[job(preset = HEAVY, timeout = 3.hours(), max_memory = 8.gb())]
async fn bhav_candles(_run: Run, archive: Archive) -> JobResult<Candles> {
    Ok(Candles { day: archive.day, rows: archive.count as u64 * 100 })
}

#[job(one_per = broker_id, retry_on = [Error, Timeout], serves = shared::eod_report)]
async fn eod_report(_run: Run, input: OhlcInput) -> JobResult<()> {
    let _ = input;
    Ok(())
}

#[job]
async fn snapshot_candles(_run: Run, day: TradingDay) -> JobResult<Candles> {
    Ok(Candles { day, rows: 1 })
}

/// What a service that starts `eod_report` through the control API shares with the product.
mod shared {
    downbeat_api::job_name!(pub(crate) eod_report: super::OhlcInput);
    downbeat_api::job_name!(pub(crate) eod_ohlc: super::OhlcInput);
}

/// Asks for tomorrow's snapshot, to run alone a day after this run was due.
#[job]
async fn snapshot_tomorrow(run: Run, day: TradingDay) -> JobResult<()> {
    let tomorrow = TradingDay(day.0.succ_opt().unwrap());
    let at = run.due_at() + chrono::TimeDelta::days(1);
    run.start(snapshot_candles, tomorrow).not_before(at).without_children().await?;
    Ok(())
}

#[job(one_at_a_time, keep_runs_at_most = 20)]
async fn token_refresh(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn page_oncall(_run: Run, ended: Ended<Archive>) -> JobResult<()> {
    let Ended::Failed(failure) = ended else { return skip("the archive did not fail") };
    let _ = failure;
    Ok(())
}

#[job]
async fn audit_trail(_run: Run, ended: Ended<Candles>) -> JobResult<()> {
    let _ = ended;
    Ok(())
}

#[job]
async fn day_report(_run: Run, (archive, candles): (Archive, Candles)) -> JobResult<()> {
    let _ = (archive, candles);
    Ok(())
}

#[command(preset = HEAVY, serves = shared::eod_ohlc)]
fn eod_ohlc(input: OhlcInput) -> Program<Candles> {
    Program::new("./compute")
        .args(["eod-ohlc", "--date"])
        .arg(input.date)
        .env("BROKER_ID", input.broker_id)
        .pass_env(["DATABASE_URL"])
}

fn nse_days(date: NaiveDate, _calendar: &Exchange) -> Day {
    if date.format("%a").to_string() == "Sun" { Day::Off("weekend".into()) } else { Day::Normal }
}

fn end_of_day(pipeline: &mut Pipeline) {
    pipeline
        .job(bhav_archive)
        .schedule(every(30.minutes()).between("18:45", "22:30").by_calendar(nse_days).input(|o| TradingDay(o.date())))
        .schedule(daily_at(["07:30"]).named("morning").input(|o| TradingDay(o.date())));
    pipeline
        .job(bhav_candles)
        .after(bhav_archive)
        .if_changed()
        .needs(snapshot_candles.done_for(|a: &Archive| a.day))
        .only_if("has files", |a: &Archive| a.count > 0);
    pipeline
        .job(snapshot_candles)
        .schedule(daily_at(["17:15"]).expire_after(3.hours()).input(|o| TradingDay(o.date())));
    pipeline.job(eod_ohlc).after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 1 }));
    pipeline.job(eod_report).after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 2 }));
    pipeline.job(day_report).after((bhav_archive, bhav_candles));
    pipeline.job(page_oncall).after_any(bhav_archive);
    pipeline.job(audit_trail).after_any(bhav_candles);
    pipeline.job(snapshot_tomorrow);
}

fn pre_market(pipeline: &mut Pipeline) {
    pipeline.job(token_refresh).schedule(daily_at(["07:33"]).expire_after(1.hours()));
}

fn definition() -> Definition {
    let mut definition = Definition::new();
    definition.zone("Asia/Kolkata");
    definition.environments(["production", "dev"]);
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Exchange { files: vec!["a".into()] }) });
    definition.pipeline("end_of_day", end_of_day);
    definition.pipeline("pre_market", pre_market);
    definition
}

#[test]
fn the_definition_is_described_without_problems() {
    let problems = downbeat::check_problems(definition());
    assert!(problems.is_empty(), "{problems:#?}");
}

#[tokio::test]
async fn a_job_function_can_be_called_directly() {
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let run = Run::for_test();
    let outcome = bhav_archive.test(run.clone(), day, &Exchange { files: vec![] }).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has not published yet".into()));
    assert_eq!(run.reported(), vec!["progress: downloading".to_owned()]);
}

#[tokio::test]
async fn a_failure_child_can_be_called_with_a_made_up_failure() {
    let failure = Failure::for_test("bhav_archive", FailedBecause::Timeout, "took longer than 10m");
    assert_eq!((failure.job.as_str(), failure.kind), ("bhav_archive", FailedBecause::Timeout));
    assert_eq!(page_oncall.test(Run::for_test(), Ended::Failed(failure)).await, Outcome::Succeeded(()));
    let cancelled = Ended::Cancelled("cancelled by hand".into());
    assert_eq!(page_oncall.test(Run::for_test(), cancelled).await, Outcome::Skipped("the archive did not fail".into()));
}

#[test]
fn a_finished_run_can_be_made_up_for_a_callback_test() {
    let mut run = downbeat::FinishedRun::for_test("bhav_archive", RunStatus::Failed);
    run.failed_because = Some(FailedBecause::Timeout);
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.started_by, downbeat::StartedBy::Program);
    assert_eq!(run.job, "bhav_archive");
    assert!(
        matches!(downbeat::Event::Finished(run), downbeat::Event::Finished(finished) if finished.job == "bhav_archive")
    );
}

#[test]
fn policies_come_from_the_attribute() {
    let policy = bhav_candles.policy();
    assert_eq!(policy.queue, "heavy");
    assert_eq!(policy.timeout, 3.hours());
    assert_eq!(policy.max_memory, Some(8.gb()));
}

#[test]
fn a_command_describes_its_program() {
    let program = eod_ohlc.test(OhlcInput { date: NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(), broker_id: 7 });
    assert_eq!(program.args, ["eod-ohlc", "--date", "2026-11-20"]);
    assert_eq!(program.env["BROKER_ID"], "7");
}

#[test]
fn not_compared_fields_do_not_change_identity() {
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let a = Archive { day, sha256: "x".into(), count: 1, fetched_at: "t1".into() };
    let b = Archive { fetched_at: "t2".into(), ..a.clone() };
    assert_eq!(a.identity(), b.identity());
}

#[tokio::test]
async fn a_test_sees_the_options_a_job_started_with() {
    let run = Run::for_test();
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    assert_eq!(snapshot_tomorrow.test(run.clone(), day).await, Outcome::Succeeded(()));

    let started = run.started_jobs();
    let (job, request) = &started[0];
    assert_eq!(job, "snapshot_candles");
    assert_eq!(request.input, serde_json::json!("2026-11-21"));
    assert_eq!(request.not_before, Some(run.due_at() + chrono::TimeDelta::days(1)));
    assert!(request.without_children && !request.even_if_queued);
}
