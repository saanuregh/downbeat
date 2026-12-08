//! A product's view of the API: tasks, programs and pipelines compile as the design writes them,
//! task functions can be tested directly, and the derive publishes what a form needs of each field.

use downbeat::prelude::*;
use downbeat::testing::TestRun;
use downbeat::{FieldShape, Shape};
use serde::{Deserialize, Serialize};
use serde_json::json;

const HEAVY: Queue = Queue::named("heavy");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct TradingDay(NaiveDate);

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
    date: NaiveDate,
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

/// Asks for tomorrow's snapshot, to run alone a day after this run was due.
#[task]
async fn snapshot_tomorrow(run: Run, day: TradingDay) -> TaskResult<()> {
    let tomorrow = TradingDay(day.0.succ_opt().unwrap());
    let at = run.due_at() + chrono::TimeDelta::days(1);
    run.start(snapshot_candles, tomorrow).wait_until(at).without_children().await?;
    Ok(())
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

#[program]
fn eod_ohlc(input: OhlcInput) -> Program {
    Program::new("./compute")
        .args(["eod-ohlc", "--date"])
        .arg(input.date)
        .env("BROKER_ID", input.broker_id)
        .pass_env(["DATABASE_URL"])
}

fn nse_dates(date: NaiveDate) -> DateIs {
    if date.format("%a").to_string() == "Sun" { DateIs::off("weekend") } else { DateIs::open() }
}

fn has_files(archive: &Archive) -> bool {
    archive.count > 0
}

fn end_of_day(pipeline: &mut Pipeline<Market>) {
    pipeline
        .task(bhav_archive)
        .attempts(3)
        .backoff(30.seconds()..=10.minutes())
        .schedule(every(30.minutes()))
        .schedule(daily_at([time!("07:30")]).named("morning"))
        .schedule(daily_at([time!("19:00")]).named("evening").decide(always));
    pipeline.task(bhav_candles).accepts(has_files).if_changed().queue(HEAVY).timeout(3.hours()).after(bhav_archive);
    pipeline.task(snapshot_candles);
    pipeline
        .task(eod_ohlc)
        .queue(HEAVY)
        .timeout(2.hours())
        .after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 1 }));
    pipeline
        .task(eod_report)
        .one_per("broker_id")
        .attempts(3)
        .retry_on([RetryOn::Error, RetryOn::Timeout])
        .after(bhav_archive.map(|a: Archive| OhlcInput { date: a.day.0, broker_id: 2 }));
    pipeline.task(day_report).after((bhav_archive, bhav_candles));
    pipeline.task(snapshot_tomorrow);
}

/// A dated task: it works for one date, and takes a broker as its other input.
#[task]
async fn broker_statement(_run: Run, date: ForDate, broker_id: u32) -> TaskResult<String> {
    Ok(format!("broker {broker_id} on {date}"))
}

/// A dated program task, run for the latest date only.
#[program]
fn export_statement(date: ForDate, broker_id: u32) -> Program {
    Program::new("/bin/export").arg(broker_id).arg(date)
}

/// For the latest NSE date before the occurrence's.
fn the_nse_date_before(o: &Occurrence) -> Fire<Dated> {
    match downbeat::dates::latest_open_before(nse_dates, o.date()) {
        Some(date) => Fire::run().for_date(date),
        None => Fire::skip("no NSE date in the month before"),
    }
}

/// Runs every occurrence, for a task of either date kind.
fn always<D: downbeat::DateKind>(_occurrence: &Occurrence) -> Fire<D> {
    Fire::run()
}

fn pre_market(pipeline: &mut Pipeline<Market>, refresh_at: chrono::NaiveTime) {
    // A rule's date kind is inferred from the task: a closure, a named fn or a generic fn.
    pipeline
        .task(token_refresh)
        .queue(HEAVY)
        .keep_runs_at_most(20)
        .schedule(daily_at([refresh_at]))
        .schedule(daily_at([time!("12:00")]).named("token_refresh_noon").decide(|_| Fire::run()))
        .schedule(every(6.hours()).named("token_refresh_often").decide(always));
    pipeline
        .task(broker_statement)
        .dates(nse_dates)
        .schedule(daily_at([time!("07:00")]).input(7).decide(the_nse_date_before))
        .needs(broker_dates.done_on_same_date());
    pipeline.task(export_statement).latest_date_only().after(broker_statement.map(|_: String| 7));
    pipeline.task(broker_dates);
}

#[task]
async fn broker_dates(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn definition() -> Definition<Market> {
    definition_refreshing_at(time!("07:33"))
}

/// The definition, with the token refreshed at this time: a value its pipeline captures.
fn definition_refreshing_at(refresh_at: chrono::NaiveTime) -> Definition<Market> {
    let mut definition = Definition::new(chrono_tz::Asia::Kolkata, || async {
        Ok::<_, std::convert::Infallible>(Market { exchange: Exchange { files: vec!["a".into()] } })
    });
    definition.pipeline("end_of_day", end_of_day);
    definition.pipeline("pre_market", move |pipeline| pre_market(pipeline, refresh_at));
    // A callback that cannot fail returns nothing; one that can returns a `Result`.
    definition.on_event(|delivery: downbeat::EventDelivery| async move {
        let _ = delivery.event;
    });
    definition
}

#[test]
fn the_definition_is_described_without_problems() {
    downbeat::testing::check(definition()).unwrap();
}

#[test]
fn a_pipeline_closure_uses_what_it_captures() {
    let schedules = downbeat::testing::Schedules::of(definition_refreshing_at(time!("06:15"))).unwrap();
    let day = downbeat::date!("2026-11-20");
    let times: Vec<_> = schedules.on("token_refresh", day).unwrap().iter().map(downbeat::Occurrence::local).collect();
    assert_eq!(times, [day.and_hms_opt(6, 15, 0).unwrap()]);
}

#[test]
fn an_on_event_closure_may_capture_values() {
    let alerts_channel = String::from("#markets");
    let mut definition = definition();
    definition.on_event(move |delivery: downbeat::EventDelivery| {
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
    let run = TestRun::dated(bhav_archive, day).with_state(Market { exchange: Exchange { files: vec![] } });
    let outcome = bhav_archive.test(&run).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has not published yet".into()));
    assert_eq!(run.progress_lines(), ["downloading"]);
}

#[tokio::test]
async fn a_test_run_records_what_the_function_warned_about() {
    let day = downbeat::date!("2026-11-20");
    let run = TestRun::dated(bhav_archive, day)
        .with_state(Market { exchange: Exchange { files: vec!["a".into(), String::new()] } });
    let outcome = bhav_archive.test(&run).await;
    assert!(matches!(outcome, Outcome::Succeeded(_)), "a run that warns still succeeds: {outcome:?}");
    assert_eq!(run.warnings(), ["the exchange listed an empty file; it is left out"]);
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
    assert!(printed.contains("    queue heavy\n    timeout 3h\n  day_report\n"), "{printed}");
    assert!(printed.contains("    queue heavy\n    keep at most 20 runs\n"), "{printed}");
}

#[test]
fn a_program_task_describes_its_program() {
    let input = OhlcInput { date: downbeat::date!("2026-11-20"), broker_id: 7 };
    let Outcome::Succeeded(program) = eod_ohlc.test(&TestRun::new(eod_ohlc), input) else {
        panic!("the program is named")
    };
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
async fn a_test_sees_the_options_a_task_started_with() {
    let due = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 11, 20, 12, 0, 0).unwrap();
    let run = TestRun::new(snapshot_tomorrow).due(due);
    let day = TradingDay(downbeat::date!("2026-11-20"));
    assert_eq!(snapshot_tomorrow.test(&run, day).await, Outcome::Succeeded(()));

    let started = run.started_all();
    let start = &started[0];
    assert_eq!(start.task, "snapshot_candles");
    assert_eq!(start.input, serde_json::json!("2026-11-21"));
    assert_eq!(start.wait_until, Some(due + chrono::TimeDelta::days(1)));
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Unread {
    #[serde(skip)]
    skipped: Stamp,
    #[serde(rename(deserialize = "read"), deserialize_with = "stamp", serialize_with = "write_stamp")]
    read_by_hand: Stamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(rename_all = "camelCase")]
struct OrderRequest {
    account_id: u32,
    #[task_data(not_compared)]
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
async fn a_dated_task_is_tested_on_a_date() {
    let day = downbeat::date!("2026-11-20");
    let outcome = broker_statement.test(&TestRun::dated(broker_statement, day), 7).await;
    assert_eq!(outcome, Outcome::Succeeded("broker 7 on 2026-11-20".into()));
}

#[test]
fn a_dated_program_task_describes_its_program_for_a_date() {
    let day = downbeat::date!("2026-11-20");
    let Outcome::Succeeded(program) = export_statement.test(&TestRun::dated(export_statement, day), 7) else {
        panic!("the program is named")
    };
    assert_eq!(program.args(), ["7", "2026-11-20"]);
}

#[test]
fn the_schedule_test_kit_says_which_date_a_run_is_for() {
    let schedules = downbeat::testing::Schedules::of(definition()).unwrap();
    let monday = downbeat::date!("2026-11-23");

    let morning = schedules.on("broker_statement", monday).unwrap();
    let date = schedules.date_for("broker_statement", &morning[0]).unwrap();
    assert_eq!(date, NaiveDate::from_ymd_opt(2026, 11, 21), "the valid date before Monday: Sunday is off");

    let archive = schedules.on("morning", monday).unwrap();
    assert_eq!(
        schedules.date_for("morning", &archive[0]).unwrap(),
        Some(monday),
        "with no rule, the occurrence's date"
    );
    let refresh = schedules.on("token_refresh", monday).unwrap();
    assert_eq!(schedules.date_for("token_refresh", &refresh[0]).unwrap(), None, "an undated task's run has none");
}
