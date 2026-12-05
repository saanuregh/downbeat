//! A product's view of the API: jobs, programs and pipelines compile as the design writes them,
//! job functions can be tested directly, and the derive publishes what a form needs of each field.

use downbeat::prelude::*;
use downbeat::testing::TestRun;
use downbeat::{FieldShape, Shape};
use serde::{Deserialize, Serialize};
use serde_json::json;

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
    if exchange.files.iter().any(String::is_empty) {
        run.warn("the exchange listed an empty file; it is left out");
    }
    Ok(Archive { day, sha256: exchange.files.join(","), count: exchange.files.len(), fetched_at: "now".into() })
}

/// A product-defined preset: a long job on the `heavy` queue.
const HEAVY: downbeat::Policy =
    downbeat::Policy { queue: "heavy", timeout: std::time::Duration::from_hours(2), ..downbeat::Policy::DEFAULT };

#[job(if_changed, preset = HEAVY, timeout = 3.hours(), max_memory = 8.gib())]
async fn bhav_candles(_run: Run, archive: Archive) -> JobResult<Candles> {
    Ok(Candles { day: archive.day, rows: archive.count as u64 * 100 })
}

#[job(one_per = broker_id, attempts = 3, retry_on = [Error, Timeout], serves = shared::eod_report)]
async fn eod_report(_run: Run, input: OhlcInput) -> JobResult<()> {
    let _ = input;
    Ok(())
}

#[job]
async fn snapshot_candles(_run: Run, day: TradingDay) -> JobResult<Candles> {
    Ok(Candles { day, rows: 1 })
}

/// What a service that starts `eod_report` through the RPC shares with the product.
mod shared {
    downbeat::declare_job!(pub(crate) eod_report: super::OhlcInput);
    downbeat::declare_job!(pub(crate) eod_ohlc: super::OhlcInput);
}

/// Asks for tomorrow's snapshot, to run alone a day after this run was due.
#[job]
async fn snapshot_tomorrow(run: Run, day: TradingDay) -> JobResult<()> {
    let tomorrow = TradingDay(day.0.succ_opt().unwrap());
    let at = run.due_at() + chrono::TimeDelta::days(1);
    run.start(snapshot_candles, tomorrow).not_before(at).without_children().await?;
    Ok(())
}

#[job(preset = HEAVY, one_at_a_time, keep_runs_at_most = 20)]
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

#[program(preset = HEAVY, serves = shared::eod_ohlc)]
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

fn nse_dates(date: NaiveDate, _calendar: &Exchange) -> DateIs {
    if date.format("%a").to_string() == "Sun" { DateIs::Off("weekend".into()) } else { DateIs::Open }
}

fn has_files(archive: &Archive) -> bool {
    archive.count > 0
}

fn end_of_day(pipeline: &mut Pipeline) {
    pipeline
        .job(bhav_archive)
        .schedule(every(30.minutes()).between("18:45", "22:30").day_rule(nse_days).input(|o| TradingDay(o.date())))
        .schedule(daily_at(["07:30"]).named("morning").input(|o| TradingDay(o.date())));
    pipeline
        .job(bhav_candles)
        .after(bhav_archive)
        .only_if(has_files)
        .needs(snapshot_candles.done_for(|a: &Archive| a.day));
    pipeline
        .job(snapshot_candles)
        .schedule(daily_at(["17:15"]).expire_after(3.hours()).input(|o| TradingDay(o.date())));
    pipeline.job(eod_ohlc).after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 1 }));
    pipeline.job(eod_report).after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 2 }));
    pipeline.job(day_report).after((bhav_archive, bhav_candles));
    pipeline.job(page_oncall).after_ended(bhav_archive);
    pipeline.job(audit_trail).after_ended(bhav_candles);
    pipeline.job(snapshot_tomorrow);
}

/// A dated job: it works for one date, and takes a broker as its other input.
#[job(dates = nse_dates)]
async fn broker_statement(_run: Run, date: ForDate, broker_id: u32) -> JobResult<String> {
    Ok(format!("broker {broker_id} on {date}"))
}

/// A dated program job, run for the latest date only.
#[program(latest_date_only)]
fn export_statement(date: ForDate, broker_id: u32) -> Program<()> {
    Program::new("/bin/export").arg(broker_id).arg(date)
}

fn pre_market(pipeline: &mut Pipeline) {
    pipeline.job(token_refresh).schedule(daily_at(["07:33"]).expire_after(1.hours()));
    pipeline
        .job(broker_statement)
        .schedule(daily_at(["07:00"]).for_previous_date().input(|_| 7))
        .needs(broker_dates.done_on_same_date());
    pipeline.job(export_statement).after(broker_statement.map(|_: String| 7));
    pipeline.job(broker_dates);
}

#[job]
async fn broker_dates(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn definition() -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition.environments(["production", "dev"]);
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Exchange { files: vec!["a".into()] }) });
    definition.pipeline("end_of_day", end_of_day);
    definition.pipeline("pre_market", pre_market);
    // A callback that cannot fail returns nothing; one that can returns a `Result`.
    definition.on_event(|delivery: downbeat::EventDelivery| async move {
        let _ = delivery.event;
    });
    definition
}

#[test]
fn the_definition_is_described_without_problems() {
    downbeat::testing::check_problems(definition()).unwrap();
}

#[tokio::test]
async fn a_job_function_can_be_called_directly() {
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let run = TestRun::new();
    let outcome = bhav_archive.test(&run, day, &Exchange { files: vec![] }).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has not published yet".into()));
    assert_eq!(run.progress_lines(), ["downloading"]);
}

#[tokio::test]
async fn a_test_run_records_what_the_function_warned_about() {
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let run = TestRun::new();
    let outcome = bhav_archive.test(&run, day, &Exchange { files: vec!["a".into(), String::new()] }).await;
    assert!(matches!(outcome, Outcome::Succeeded(_)), "a run that warns still succeeds: {outcome:?}");
    assert_eq!(run.warnings(), ["the exchange listed an empty file; it is left out"]);
}

#[tokio::test]
async fn a_failure_child_can_be_called_with_a_made_up_failure() {
    let failure = Failure::for_test("bhav_archive", FailedBecause::Timeout, "took longer than 10m");
    assert_eq!((failure.job.as_str(), failure.failed_because), ("bhav_archive", FailedBecause::Timeout));
    assert_eq!(page_oncall.test(&TestRun::new(), Ended::Failed(failure)).await, Outcome::Succeeded(()));
    let cancelled = Ended::Cancelled("cancelled by hand".into());
    assert_eq!(page_oncall.test(&TestRun::new(), cancelled).await, Outcome::Skipped("the archive did not fail".into()));
}

#[test]
fn a_finished_run_can_be_made_up_for_a_callback_test() {
    let mut run = downbeat::RunView::for_test("bhav_archive", RunStatus::Failed);
    run.failed_because = Some(FailedBecause::Timeout);
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.started_by, downbeat::StartedBy::Client);
    assert_eq!(run.job, "bhav_archive");
    assert!(
        matches!(downbeat::Event::Finished(run), downbeat::Event::Finished(finished) if finished.job == "bhav_archive")
    );
}

#[test]
fn policies_come_from_the_attribute() {
    // The attribute writes the policy into a hidden function on the job's handle.
    let policy = bhav_candles::__policy();
    assert_eq!(policy.queue, "heavy");
    assert_eq!(policy.timeout, 3.hours());
    assert_eq!(policy.max_memory, Some(8.gib()));
    // A preset that leaves the turn alone takes the attribute's.
    assert_eq!(token_refresh::__policy().turn, downbeat::Turn::OneAtATime);
}

#[test]
fn a_program_job_describes_its_program() {
    let input = OhlcInput { date: NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(), broker_id: 7 };
    let Outcome::Succeeded(program) = eod_ohlc.test(&TestRun::new(), input) else { panic!("the program is named") };
    assert_eq!(program.program(), "./compute");
    assert_eq!(program.args(), ["eod-ohlc", "--date", "2026-11-20"]);
    assert_eq!(program.env()["BROKER_ID"], "7");
    assert_eq!(program.pass_env(), ["DATABASE_URL"]);
    assert_eq!(program.dir(), None);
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
    let due = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 11, 20, 12, 0, 0).unwrap();
    let run = TestRun::new().due(due);
    let day = TradingDay(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    assert_eq!(snapshot_tomorrow.test(&run, day).await, Outcome::Succeeded(()));

    let started = run.started_all();
    let start = &started[0];
    assert_eq!(start.job, "snapshot_candles");
    assert_eq!(start.input, serde_json::json!("2026-11-21"));
    assert_eq!(start.not_before, Some(due + chrono::TimeDelta::days(1)));
    assert!(start.without_children && !start.even_if_queued);
}

// ---- What the derive publishes about each field: values to pick from and descriptions.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Venue {
    Nse,
    Bse,
}

/// Which exchange's files to read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Fetch {
    /// The exchange whose files to read.
    ///
    /// Each one publishes at its own time.
    exchange: Venue,
    /// Leave empty for every segment.
    segment: Option<Venue>,
    day: NaiveDate,
    #[serde(deserialize_with = "any_venue")]
    read_by_hand: Venue,
    also: Vec<Venue>,
}

fn any_venue<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Venue, D::Error> {
    Venue::deserialize(deserializer)
}

/// A type with no serde code, which serde never reads in the structs below.
#[derive(Debug, Clone, PartialEq, Default)]
struct Stamp(u64);

fn stamp<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Stamp, D::Error> {
    u64::deserialize(deserializer).map(Stamp)
}

fn write_stamp<S: serde::Serializer>(stamp: &Stamp, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(stamp.0)
}

/// Fields serde skips, reads with the product's functions after a list-form option, or a struct
/// converted through another type: the derive must not ask their types for values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
struct Unread {
    #[serde(skip)]
    skipped: Stamp,
    #[serde(rename(deserialize = "read"), deserialize_with = "stamp", serialize_with = "write_stamp")]
    read_by_hand: Stamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
#[serde(from = "RawStamped", into = "RawStamped")]
struct Stamped {
    stamp: Stamp,
}

#[derive(Serialize, Deserialize)]
struct RawStamped {
    stamp: u64,
}

impl From<RawStamped> for Stamped {
    fn from(raw: RawStamped) -> Self {
        Stamped { stamp: Stamp(raw.stamp) }
    }
}

impl From<Stamped> for RawStamped {
    fn from(stamped: Stamped) -> Self {
        RawStamped { stamp: stamped.stamp.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
#[serde(bound(deserialize = "T: serde::de::DeserializeOwned"))]
struct Tagged<T: Serialize + serde::de::DeserializeOwned + Send + Sync + 'static> {
    tag: T,
    exchange: Venue,
}

fn field<'a>(shape: &'a Shape, name: &str) -> &'a FieldShape {
    shape.fields.iter().find(|field| field.name == name).unwrap()
}

#[test]
fn an_enum_field_lists_its_values() {
    let shape = Fetch::shape();
    assert_eq!(field(&shape, "exchange").values, ["nse", "bse"]);
    assert_eq!(field(&shape, "segment").values, ["nse", "bse"]);
    assert!(field(&shape, "day").values.is_empty());
}

#[test]
fn a_list_of_an_enum_lists_its_items_values() {
    let shape = Fetch::shape();
    let also = field(&shape, "also");
    assert_eq!(also.values, ["nse", "bse"]);
    assert!(also.list);
    assert!(!field(&shape, "exchange").list);
    assert_eq!(
        shape.json_schema()["properties"]["also"],
        json!({ "type": "array", "items": { "type": "string", "enum": ["nse", "bse"] } })
    );
}

#[test]
fn a_field_serde_does_not_read_with_its_own_type_lists_none() {
    assert!(Unread::shape().fields.iter().all(|field| field.values.is_empty()));
    assert!(Stamped::shape().fields.iter().all(|field| field.values.is_empty()));
}

#[test]
fn a_field_read_its_own_way_or_of_a_generic_type_lists_none() {
    assert!(field(&Fetch::shape(), "read_by_hand").values.is_empty());
    let tagged = Tagged::<Venue>::shape();
    assert!(field(&tagged, "tag").values.is_empty());
    assert_eq!(field(&tagged, "exchange").values, ["nse", "bse"]);
}

#[test]
fn a_field_takes_its_doc_comment_as_its_description() {
    let shape = Fetch::shape();
    assert_eq!(
        field(&shape, "exchange").description.as_deref(),
        Some("The exchange whose files to read.\n\nEach one publishes at its own time.")
    );
    assert_eq!(field(&shape, "segment").description.as_deref(), Some("Leave empty for every segment."));
    assert_eq!(field(&shape, "day").description, None);
}

#[test]
fn the_schema_lists_the_values_and_descriptions() {
    let schema = Fetch::shape().json_schema();
    assert_eq!(
        schema["properties"]["exchange"],
        json!({
            "type": "string",
            "enum": ["nse", "bse"],
            "description": "The exchange whose files to read.\n\nEach one publishes at its own time.",
        })
    );
    assert_eq!(
        schema["properties"]["segment"],
        json!({
            "anyOf": [{ "type": "string", "enum": ["nse", "bse"] }, { "type": "null" }],
            "description": "Leave empty for every segment.",
        })
    );
    assert_eq!(schema["properties"]["day"], json!({ "type": "string", "format": "date" }));
}

#[test]
fn the_shape_leaves_out_empty_values_and_descriptions() {
    let published = serde_json::to_value(Fetch::shape()).unwrap();
    assert_eq!(published["fields"][2], json!({ "name": "day", "type_name": "NaiveDate", "compared": true }));
}

/// Named as serde names them: camelCase for the struct, with one field's own name, and fields
/// serde skips one way or both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JobData)]
#[serde(rename_all = "camelCase")]
struct OrderRequest {
    account_id: u32,
    #[job_data(not_compared)]
    request_id: String,
    #[serde(rename = "Kind")]
    order_kind: String,
    #[serde(skip)]
    cache: Option<u32>,
    #[serde(skip_deserializing)]
    computed: u32,
    #[serde(skip_serializing)]
    written_never: u32,
}

#[test]
fn the_shape_names_fields_as_serde_reads_them_and_leaves_out_what_it_never_reads() {
    let names: Vec<String> = OrderRequest::shape().fields.into_iter().map(|field| field.name).collect();
    assert_eq!(names, ["accountId", "requestId", "Kind", "writtenNever"]);
}

#[test]
fn a_not_compared_field_of_a_renamed_struct_does_not_change_identity() {
    let a = OrderRequest {
        account_id: 7,
        request_id: "first".into(),
        order_kind: "buy".into(),
        cache: None,
        computed: 0,
        written_never: 0,
    };
    let b = OrderRequest { request_id: "second".into(), ..a.clone() };
    assert_eq!(a.identity(), b.identity());
    assert_ne!(a.identity(), OrderRequest { account_id: 8, ..a.clone() }.identity());
}

#[tokio::test]
async fn a_dated_job_is_tested_on_a_date() {
    let day = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
    let outcome = broker_statement.test(&TestRun::new().for_date(day), 7).await;
    assert_eq!(outcome, Outcome::Succeeded("broker 7 on 2026-11-20".into()));
}

#[tokio::test]
#[should_panic(expected = "a dated job's test needs TestRun::new().for_date(date)")]
async fn a_dated_job_s_test_without_a_date_panics() {
    let _ = broker_statement.test(&TestRun::new(), 7).await;
}

#[test]
fn a_dated_program_job_describes_its_program_for_a_date() {
    let day = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
    let Outcome::Succeeded(program) = export_statement.test(&TestRun::new().for_date(day), 7) else {
        panic!("the program is named")
    };
    assert_eq!(program.args(), ["7", "2026-11-20"]);
}

#[tokio::test]
async fn the_schedule_test_kit_says_which_date_a_run_is_for() {
    let schedules = downbeat::testing::Schedules::of(definition(), None).unwrap();
    let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();

    let morning = schedules.on("broker_statement", monday).await.unwrap();
    let date = schedules.date_for("broker_statement", &morning[0]).await.unwrap();
    assert_eq!(date, NaiveDate::from_ymd_opt(2026, 11, 21), "the valid date before Monday: Sunday is off");

    let archive = schedules.on("morning", monday).await.unwrap();
    assert_eq!(schedules.date_for("morning", &archive[0]).await.unwrap(), None, "an undated job's run has none");
}
