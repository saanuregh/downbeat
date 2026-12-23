//! The test kit's whole-day view and typed answers: every schedule's firings on a date, the
//! schedules each deployment's definition has, a lookup error that names an unknown schedule, and
//! a test run: its settings as a task function reads them, and what the function did; and a chain
//! test's record, as a run decided at a past time reads it.

use downbeat::prelude::*;
use downbeat::testing::{ChainTest, Firing, ScheduleLookup, Schedules, TestRun, Waiting, WaitingFor, check_from};
use serde_json::json;

#[task]
async fn statement(_run: Run, date: ForDate, broker_id: u32) -> TaskResult<()> {
    let _ = (date, broker_id);
    Ok(())
}

#[task]
async fn fetch(_run: Run, broker_id: u32) -> TaskResult<()> {
    let _ = broker_id;
    Ok(())
}

#[task]
async fn ping(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn seed(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Scheduled only in production.
#[task]
async fn back_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// What a task function reads of its run's time: now, today and when it was due.
#[task]
async fn read_clock(run: Run) -> TaskResult<(Timestamp, Date, Timestamp)> {
    Ok((run.now(), run.today(), run.due_at()))
}

/// Returns the name of the task its run is of.
#[task]
async fn tells_its_name(run: Run) -> TaskResult<String> {
    Ok(run.task().to_owned())
}

/// Counts up from its last checkpoint, saving each step, until asked to stop.
#[task]
async fn count_up(run: Run, steps: u32) -> TaskResult<u32> {
    let mut count = run.last_checkpoint::<u32>().unwrap_or(0);
    for _ in 0..steps {
        if run.asked_to_stop() {
            return not_ready("asked to stop");
        }
        count += 1;
        run.checkpoint(&count).await?;
        run.progress(format!("at {count}"));
    }
    Ok(count)
}

/// Writes nothing on a dry run.
#[task]
async fn write_report(_run: Run, dry_run: DryRun) -> TaskResult<String> {
    Ok(if dry_run.is_on() { "would write".into() } else { "written".into() })
}

/// The deployments the product's definition is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deployment {
    Production,
    Dev,
}

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn brokers(pipeline: &mut Pipeline, deployment: Deployment) {
    pipeline.task(statement).schedule(daily_at(time!("07:00")).label("morning").with_input(7));
    let production = deployment == Deployment::Production;
    let fetches = pipeline.task(fetch);
    if production {
        fetches.schedule(daily_at(time!("07:00")).label("morning").with_input(3));
    }
    let back_ups = pipeline.task(back_up);
    if production {
        back_ups.schedule(daily_at(time!("23:00")).label("nightly_backup"));
    }
    let seeds = pipeline.task(seed);
    if !production {
        seeds.schedule(daily_at(time!("06:00")).label("dev"));
    }
    pipeline
        .task(ping)
        .schedule(every(1.hours()).label("hourly_ping"))
        .schedule(daily_at(time!("12:00")).label("weekday_ping").on(weekdays));
    pipeline.task(read_clock);
    pipeline.task(tells_its_name);
    pipeline.task(reads_its_date);
    pipeline.task(count_up);
    pipeline.task(write_report);
    pipeline.task(stops_as_told);
}

fn definition_for(deployment: Deployment) -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition = definition.pipeline("brokers", move |pipeline| brokers(pipeline, deployment));
    definition = definition.pipeline("late_day", late_day);
    definition
}

fn monday() -> Date {
    downbeat::date!("2026-11-23")
}

#[task]
async fn upstream(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Needs `upstream` done on its date, and may start at 16:00.
#[task]
async fn after_four(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn four_pm(date: Date) -> civil::DateTime {
    date.to_datetime(time!("16:00"))
}

fn late_day(pipeline: &mut Pipeline) {
    pipeline.task(upstream);
    pipeline.task(after_four).not_before(four_pm).needs(upstream.done_on_same_date());
}

#[test]
fn a_chain_test_decides_a_waiting_run_with_only_the_successes_before_the_time_it_waited_for() {
    let test = ChainTest::of(definition_for(Deployment::Production)).unwrap();
    test.clock_at(monday().to_datetime(time!("09:00")));
    let waits = test.start(after_four, monday());
    test.clock_at(monday().to_datetime(time!("17:00")));
    test.start(upstream, monday()).succeeds(upstream, &());

    assert_eq!(waits.ready(), Vec::<&str>::new(), "at 16:00, upstream had not succeeded");
    assert_eq!(waits.why_not(after_four).as_deref(), Some("Skipped: upstream has not succeeded for 2026-11-23."));
}

#[test]
fn names_lists_the_schedules_of_each_deployment_s_definition() {
    let production = Schedules::of(definition_for(Deployment::Production)).unwrap();
    assert_eq!(
        production.names(),
        ["back_up_nightly_backup", "fetch_morning", "ping_hourly_ping", "ping_weekday_ping", "statement_morning"]
    );
    let dev = Schedules::of(definition_for(Deployment::Dev)).unwrap();
    assert_eq!(dev.names(), ["ping_hourly_ping", "ping_weekday_ping", "seed_dev", "statement_morning"]);
}

#[test]
fn a_day_lists_every_firing_by_time_then_name() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let day: Vec<Firing> = schedules.day(monday()).unwrap();

    let order: Vec<(Time, &str)> =
        day.iter().map(|firing| (firing.occurrence.local().time(), firing.schedule.as_str())).collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);
    let once: Vec<&Firing> = day.iter().filter(|firing| !firing.repeats).collect();
    let once_order: Vec<(Time, &str)> =
        once.iter().map(|firing| (firing.occurrence.local().time(), firing.schedule.as_str())).collect();
    assert_eq!(&once_order[..2], [(time!("07:00"), "fetch_morning"), (time!("07:00"), "statement_morning")]);
    assert!(day.iter().all(|firing| firing.schedule != "seed_dev"), "seed_dev is for dev only");

    let fetch_firing = once[0];
    assert_eq!(
        (fetch_firing.task.as_str(), &fetch_firing.input, fetch_firing.for_date, fetch_firing.repeats),
        ("fetch", &json!(3), Some(monday()), false),
        "a task whose function takes no date runs for the occurrence's date too"
    );
    let statement_firing = once[1];
    assert_eq!((statement_firing.task.as_str(), statement_firing.for_date), ("statement", Some(monday())));

    let pings: Vec<_> = day.iter().filter(|firing| firing.repeats).map(|firing| firing.occurrence.clone()).collect();
    assert_eq!(pings, schedules.on("ping_hourly_ping", monday()).unwrap());
    assert!(day.iter().filter(|firing| firing.repeats).all(|firing| firing.schedule == "ping_hourly_ping"));
}

#[test]
fn a_day_says_why_a_rule_skips_an_occurrence_and_on_lists_only_those_that_run() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let saturday = downbeat::date!("2026-11-28");
    let skipped: Vec<_> = schedules
        .day(saturday)
        .unwrap()
        .into_iter()
        .filter(|firing| firing.schedule == "ping_weekday_ping")
        .map(|firing| firing.skipped)
        .collect();
    assert_eq!(skipped, [Some("2026-11-28 is not one of weekdays".to_owned())]);
    assert!(schedules.on("ping_weekday_ping", saturday).unwrap().is_empty());

    let monday_ping =
        schedules.day(monday()).unwrap().into_iter().find(|firing| firing.schedule == "ping_weekday_ping");
    assert_eq!(monday_ping.map(|firing| firing.skipped), Some(None));
    assert_eq!(schedules.on("ping_weekday_ping", monday()).unwrap().len(), 1);
}

#[test]
fn a_lookup_names_a_schedule_the_definition_does_not_have() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let typo = schedules.on("fetch_mornin", monday()).unwrap_err();
    assert_eq!(typo, ScheduleLookup::Unknown("fetch_mornin".into()));
    assert_eq!(typo.to_string(), "there is no schedule named fetch_mornin");

    let in_dev_only = schedules.on("seed_dev", monday()).unwrap_err();
    assert_eq!(in_dev_only, ScheduleLookup::Unknown("seed_dev".into()));
}

#[tokio::test]
async fn a_test_run_reads_the_time_and_date_it_is_given() {
    // 20:00 UTC on Monday is 01:30 on Tuesday in Kolkata.
    let instant = downbeat::time::at(monday(), time!("20:00"), "UTC");
    let due = downbeat::time::at(monday(), time!("03:45"), "UTC");
    let run = TestRun::new(read_clock).due_at(due).clock_at(instant).in_zone("Asia/Kolkata");
    let Outcome::Succeeded((now, today, due_at)) = read_clock.test(&run).await else { panic!("the clock reads") };
    assert_eq!((now, today), (instant, downbeat::date!("2026-11-24")));
    assert_eq!(due_at, due, "the clock does not move the due time");
    let Outcome::Succeeded((_, today, _)) = read_clock.test(&TestRun::new(read_clock).clock_at(instant)).await else {
        panic!("the clock reads")
    };
    assert_eq!(today, monday(), "a test run's zone is UTC unless given");
}

#[tokio::test]
async fn a_test_run_names_its_task() {
    let run = TestRun::new(tells_its_name);
    assert_eq!(tells_its_name.test(&run).await, Outcome::Succeeded("tells_its_name".to_owned()));
}

/// The date its run is for.
#[task]
async fn reads_its_date(_run: Run, date: ForDate) -> TaskResult<Date> {
    Ok(*date)
}

#[tokio::test]
async fn a_test_run_hands_its_date_to_a_function_that_reads_it_and_one_that_does_not_runs_the_same() {
    let friday = downbeat::date!("2026-11-27");
    let run = TestRun::new(reads_its_date).for_date(friday);
    assert_eq!(reads_its_date.test(&run).await, Outcome::Succeeded(friday));
    // 20:00 UTC on Monday is 01:30 on Tuesday in Kolkata: without a date, the run is for its today.
    let instant = downbeat::time::at(monday(), time!("20:00"), "UTC");
    let run = TestRun::new(reads_its_date).clock_at(instant).in_zone("Asia/Kolkata");
    assert_eq!(reads_its_date.test(&run).await, Outcome::Succeeded(downbeat::date!("2026-11-24")));

    let run = TestRun::new(read_clock).for_date(friday).clock_at(instant);
    let Outcome::Succeeded((now, today, _)) = read_clock.test(&run).await else { panic!("the clock reads") };
    assert_eq!((now, today), (instant, monday()), "a function that takes no date runs as without one");
}

#[tokio::test]
async fn a_test_run_without_a_time_reads_the_real_clock() {
    let before = Timestamp::now();
    let Outcome::Succeeded((now, _, _)) = read_clock.test(&TestRun::new(read_clock)).await else {
        panic!("the clock reads")
    };
    assert!(before <= now && now <= Timestamp::now());
}

#[tokio::test]
async fn a_test_run_continues_from_a_checkpoint_and_records_the_ones_saved() {
    let run = TestRun::new(count_up).last_checkpoint(&40_u32);
    assert_eq!(count_up.test(&run, 2).await, Outcome::Succeeded(42));
    assert_eq!(run.checkpoints::<u32>(), [41, 42]);
    assert_eq!(run.progress_lines(), ["at 41", "at 42"]);
}

#[tokio::test]
async fn a_cancelled_test_run_is_asked_to_stop() {
    let run = TestRun::new(count_up).already_asked_to_stop();
    assert_eq!(count_up.test(&run, 2).await, Outcome::NotReady("asked to stop".into()));
    assert!(run.checkpoints::<u32>().is_empty());
}

/// Once asked to stop, ends as `how` says: 0 an error, 1 `fail_without_retry`, 2 `Ok`. Before that, an error.
#[task]
async fn stops_as_told(run: Run, how: u32) -> TaskResult<u32> {
    if !run.asked_to_stop() {
        return fail("broke");
    }
    match how {
        0 => fail("stopped at row 500"),
        1 => fail_without_retry("the account closed"),
        _ => Ok(how),
    }
}

// A failure once the run was asked to stop is the stop's; a decision or a result stands.
#[tokio::test]
async fn a_test_run_asked_to_stop_reads_an_error_as_stopped() {
    let asked = || TestRun::new(stops_as_told).already_asked_to_stop();
    assert_eq!(stops_as_told.test(&asked(), 0).await, Outcome::Stopped("stopped at row 500".into()));
    assert_eq!(stops_as_told.test(&asked(), 1).await, Outcome::Failed("the account closed".into()));
    assert_eq!(stops_as_told.test(&asked(), 2).await, Outcome::Succeeded(2));
    assert_eq!(
        stops_as_told.test(&TestRun::new(stops_as_told), 0).await,
        Outcome::Failed("broke".into()),
        "never asked to stop, an error is a failure"
    );
}

#[tokio::test]
async fn a_dry_test_run_is_a_dry_run() {
    assert_eq!(
        write_report.test(&TestRun::new(write_report).dry_run()).await,
        Outcome::Succeeded("would write".into())
    );
    assert_eq!(write_report.test(&TestRun::new(write_report)).await, Outcome::Succeeded("written".into()));
    assert!(DryRun::from(true).is_on() && !DryRun::from(false).is_on(), "a helper's test makes its own");
}

fn ten_am(date: Date) -> civil::DateTime {
    date.to_datetime(time!("10:00"))
}

fn panics_on_mid_2030(date: Date) -> bool {
    assert_ne!(date, downbeat::date!("2030-06-15"), "boom on 2030-06-15");
    true
}

fn custom_definition(zone: &str, configure: impl Fn(&mut Pipeline) + Send + Sync + 'static) -> Definition {
    let mut def = Definition::new(zone);
    def = def.pipeline("brokers", |pipeline| brokers(pipeline, Deployment::Production));
    def = def.pipeline("custom", configure);
    def
}

#[test]
fn chain_test_expires_ready_run_past_expiry() {
    let def = custom_definition("Asia/Kolkata", |p| {
        p.task(upstream)
            .start_by(ten_am)
            .schedule(daily_at(time!("09:00")).label("short_morning").start_within(30.minutes()));
        p.task(after_four);
    });
    let test = ChainTest::of(def).unwrap();

    // Schedule run with expires_at (09:30): ready at 09:00, expired once clock reaches 09:30.
    let scheduled = test.fire("upstream_short_morning", monday().to_datetime(time!("09:00")));
    assert_eq!(scheduled.ready(), ["upstream"]);
    test.clock_at(monday().to_datetime(time!("09:30")));
    assert_eq!(scheduled.ready(), Vec::<&str>::new());
    let reason = scheduled.why_not(upstream).expect("scheduled run expired");
    assert!(reason.starts_with("Expired:"), "{reason}");

    // Manual start without expires_at: ready at 09:00, expired once clock passes 10:00 start_by.
    test.clock_at(monday().to_datetime(time!("09:00")));
    let manual = test.start(upstream, monday());
    assert_eq!(manual.ready(), ["upstream"]);
    test.clock_at(monday().to_datetime(time!("10:01")));
    assert_eq!(manual.ready(), Vec::<&str>::new());
    let reason = manual.why_not(upstream).expect("manual run expired past start_by");
    assert!(reason.starts_with("Expired:"), "{reason}");
}

#[test]
fn chain_test_expires_waiting_run_before_not_before_passes() {
    let def = custom_definition("Asia/Kolkata", |p| {
        p.task(upstream);
        p.task(after_four)
            .not_before(four_pm)
            .start_within(1.hours())
            .schedule(daily_at(time!("09:00")).label("early_schedule").start_within(30.minutes()));
    });
    let test = ChainTest::of(def).unwrap();

    // Scheduled run expires at 09:30 (expires_at) while waiting for 16:00 not_before.
    let scheduled = test.fire("after_four_early_schedule", monday().to_datetime(time!("09:00")));
    assert_eq!(scheduled.waiting().len(), 1);
    test.clock_at(monday().to_datetime(time!("09:30")));
    assert!(scheduled.waiting().is_empty(), "expired before not_before");
    assert_eq!(scheduled.ready(), Vec::<&str>::new());
    let reason = scheduled.why_not(after_four).expect("scheduled run expired while waiting");
    assert!(reason.starts_with("Expired:"), "{reason}");

    // Manual start expires after 10:00 (start_within = 1h) while waiting for 16:00 not_before.
    test.clock_at(monday().to_datetime(time!("09:00")));
    let manual = test.start(after_four, monday());
    assert_eq!(manual.waiting().len(), 1);
    test.clock_at(monday().to_datetime(time!("10:01")));
    assert!(manual.waiting().is_empty(), "expired past start_within before not_before");
    assert_eq!(manual.ready(), Vec::<&str>::new());
    let reason = manual.why_not(after_four).expect("manual run expired while waiting");
    assert!(reason.starts_with("Expired:"), "{reason}");
}

// A failing `dates` rule is a failed try, as on a worker: tried again after the task's backoff
// while retries are left, then failed.
#[test]
fn chain_test_tries_a_failing_dates_rule_again_while_retries_are_left() {
    let def = custom_definition("UTC", |p| {
        p.task(upstream).dates(panics_on_mid_2030).retries(1).retry_on([Failure::Error]).retry_after(5.minutes());
        p.task(after_four);
    });
    let test = ChainTest::of(def).unwrap();
    let day = downbeat::date!("2030-06-15");
    test.clock_at(day.to_datetime(time!("09:00")));
    let chain = test.start(upstream, day);
    let waiting = chain.waiting();
    assert_eq!(waiting.len(), 1, "{:?}", chain.why_not(upstream));
    let five_past = downbeat::jiff::tz::TimeZone::UTC.to_timestamp(day.to_datetime(time!("09:05"))).unwrap();
    assert_eq!(waiting[0].for_what, WaitingFor::Time(five_past), "{waiting:?}");

    test.clock_at(day.to_datetime(time!("09:05")));
    assert!(chain.waiting().is_empty());
    let reason = chain.why_not(upstream).expect("failed once its retry failed too");
    assert!(reason.contains("boom on 2030-06-15"), "{reason}");
}

#[test]
fn a_chain_test_shows_what_a_run_waits_for() {
    let def = custom_definition("UTC", |p| {
        p.task(upstream);
        p.task(after_four).waits_for(upstream.done_on_same_date());
    });
    let test = ChainTest::of(def).unwrap();
    test.clock_at(monday().to_datetime(time!("09:00")));
    let waits = test.start(after_four, monday());
    let reason = "Waiting for upstream to succeed for 2026-11-23; it starts when it has.";
    assert_eq!(
        waits.waiting(),
        [Waiting { task: "after_four", for_what: WaitingFor::Tasks(vec!["upstream"]), reason: reason.into() }]
    );
    assert_eq!(waits.why_not(after_four).as_deref(), Some(reason));

    test.clock_at(monday().to_datetime(time!("09:01")));
    test.start(upstream, monday()).succeeds(upstream, &());
    assert_eq!(waits.ready(), ["after_four"], "a success in another chain ends the wait at once");
    assert!(waits.waiting().is_empty());
}

#[test]
fn check_from_uses_given_date_deterministically() {
    let make_def = || {
        custom_definition("UTC", |p| {
            p.task(upstream).schedule(daily_at(time!("09:00")).label("mid_2030").on(panics_on_mid_2030));
            p.task(after_four);
        })
    };

    let err = check_from(make_def(), downbeat::date!("2030-01-01")).unwrap_err();
    assert!(err.lines().iter().any(|line| line.contains("2030-06-15")), "unexpected problems: {err}");

    assert!(check_from(make_def(), downbeat::date!("2030-06-16")).is_ok());
    assert!(check_from(make_def(), downbeat::date!("2028-01-01")).is_ok());
}

/// Counts the day's trades.
#[task]
async fn count_trades(_run: Run) -> TaskResult<u32> {
    Ok(0)
}

/// Reports the trades `count_trades` counted.
#[task]
async fn report_trades(_run: Run, trades: u32) -> TaskResult<()> {
    let _ = trades;
    Ok(())
}

fn trades(pipeline: &mut Pipeline) {
    pipeline.task(count_trades).schedule(daily_at(time!("09:00"))).schedule(daily_at(time!("18:00")).label("evening"));
    pipeline.task(report_trades).after(count_trades);
}

/// The text `act` panics with.
fn panic_text(act: impl FnOnce()) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(act)).expect_err("it panics");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

#[test]
fn a_chain_is_played_by_names_alone() {
    let test = ChainTest::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    assert_eq!(test.followers_of("count_trades"), ["report_trades"]);
    assert_eq!(test.leads_to("count_trades"), ["report_trades"]);

    let mut chain = test.fire("count_trades", monday().to_datetime(time!("09:00")));
    assert_eq!(chain.ready(), ["count_trades"]);
    let wrong = panic_text(|| {
        chain.succeeds("count_trades", &json!("twelve"));
    });
    assert!(wrong.contains("count_trades's output type"), "{wrong}");
    chain.succeeds("count_trades", &json!(12));
    assert_eq!(chain.input_of("report_trades"), Some(json!(12)));
    chain.fails("report_trades");
    assert_eq!(chain.why_not("report_trades"), None);

    let started = test.start_with("report_trades", monday(), &json!(3));
    assert_eq!(started.ready(), ["report_trades"]);
}

#[test]
fn an_unknown_name_panics_and_lists_the_names() {
    let test = ChainTest::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    let message = panic_text(|| {
        test.followers_of("count_trade");
    });
    assert!(message.starts_with("count_trade is named in no pipeline of this definition; the tasks are "), "{message}");
    assert!(message.contains("count_trades, ") && message.contains("report_trades"), "{message}");

    let schedules = Schedules::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    let message = panic_text(|| {
        schedules.of_task("count_trade");
    });
    assert!(message.contains("the tasks are "), "{message}");
}

#[test]
fn fire_takes_a_handle_and_a_label() {
    let test = ChainTest::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    let morning = test.fire(count_trades, monday().to_datetime(time!("09:00")));
    assert_eq!(morning.ready(), ["count_trades"]);
    let evening = test.fire((count_trades, "evening"), monday().to_datetime(time!("18:00")));
    assert_eq!(evening.ready(), ["count_trades"]);

    let schedules = Schedules::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    assert_eq!(schedules.on((count_trades, "evening"), monday()).unwrap().len(), 1);
    let names = schedules.names();
    let stored = names.iter().find(|name| name.ends_with("_evening")).unwrap();
    assert_eq!(schedules.on(stored.as_str(), monday()).unwrap().len(), 1, "the name it is stored under");

    let message = panic_text(|| {
        test.fire(ping, monday().to_datetime(time!("12:00")));
    });
    assert!(message.contains("ping has no schedule without a label"), "{message}");
    assert!(message.contains("ping_hourly_ping, ping_weekday_ping"), "{message}");
}
