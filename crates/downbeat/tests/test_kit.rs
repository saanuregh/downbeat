//! The test kit's whole-day view and typed answers: every schedule's firings on a date, the
//! schedules each deployment's definition has, a lookup error that names an unknown schedule, a
//! test run's settings and records, and `check` / `Simulator` graph and rule assertions.

use downbeat::prelude::*;
use downbeat::rpc::types::{QueuedBecause, RunStatus};
use downbeat::testing::{Firing, ScheduleLookup, Schedules, Simulator, TestRun, check, check_from};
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

#[tokio::test]
async fn a_simulator_decides_a_waiting_run_at_its_not_before_time_before_later_successes() {
    let mut sim =
        Simulator::stubbed(definition_for(Deployment::Production), monday().to_datetime(time!("09:00"))).unwrap();
    sim.set_server_online(false);
    let waits = sim.start(after_four, ()).for_date(monday()).await.unwrap().run_id();
    sim.advance_to(monday().to_datetime(time!("17:00"))).await;
    sim.start(upstream, ()).for_date(monday()).await.unwrap();
    sim.run_until_idle().await;

    let waited = sim.run(waits).unwrap();
    assert_eq!(waited.status, RunStatus::Skipped, "at 16:00, upstream had not succeeded");
    assert_eq!(waited.reason, "Skipped: upstream has not succeeded for 2026-11-23.");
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

#[tokio::test]
async fn simulator_expires_ready_run_past_expiry() {
    let def = custom_definition("Asia/Kolkata", |p| {
        p.task(upstream)
            .start_by(ten_am)
            .schedule(daily_at(time!("09:00")).label("short_morning").start_within(30.minutes()));
        p.task(after_four);
    });
    let mut sim = Simulator::stubbed(def, monday().to_datetime(time!("08:59"))).unwrap().only_pipelines(["custom"]);
    sim.set_workers_online(false);

    // Schedule run with expires_at (09:30): queued at 09:00, expired once clock reaches 09:30.
    sim.advance_to(monday().to_datetime(time!("09:00"))).await;
    let scheduled = sim.runs_of(upstream)[0].run_id;
    assert_eq!(sim.run(scheduled).unwrap().status, RunStatus::Queued);
    sim.advance_to(monday().to_datetime(time!("09:30"))).await;
    let expired = sim.run(scheduled).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert!(expired.reason.starts_with("Expired:"), "{}", expired.reason);

    // Manual start past 10:00 start_by expires once a worker tries to prepare it.
    let manual = sim.start(upstream, ()).for_date(monday()).await.unwrap().run_id();
    sim.advance_to(monday().to_datetime(time!("10:01"))).await;
    sim.set_workers_online(true);
    sim.run_until_idle().await;
    let expired = sim.run(manual).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert!(expired.reason.starts_with("Expired:"), "{}", expired.reason);
}

#[tokio::test]
async fn simulator_expires_waiting_run_before_not_before_passes() {
    let def = custom_definition("Asia/Kolkata", |p| {
        p.task(upstream);
        p.task(after_four)
            .not_before(four_pm)
            .start_within(1.hours())
            .schedule(daily_at(time!("09:00")).label("early_schedule").start_within(30.minutes()));
    });
    let mut sim = Simulator::stubbed(def, monday().to_datetime(time!("08:59"))).unwrap().only_pipelines(["custom"]);

    // Scheduled run expires at 09:30 (expires_at) while waiting for 16:00 not_before.
    sim.advance_to(monday().to_datetime(time!("09:00"))).await;
    let scheduled = sim.runs_of(after_four)[0].run_id;
    assert_eq!(sim.run(scheduled).unwrap().queued_because, Some(QueuedBecause::ScheduledLater));
    sim.advance_to(monday().to_datetime(time!("09:30"))).await;
    let expired = sim.run(scheduled).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert!(expired.reason.starts_with("Expired:"), "{}", expired.reason);

    // Manual start expires after 10:30 (start_within = 1h from 09:30) while waiting for 16:00 not_before.
    let manual = sim.start(after_four, ()).for_date(monday()).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(manual).unwrap().queued_because, Some(QueuedBecause::ScheduledLater));
    sim.advance_to(monday().to_datetime(time!("10:31"))).await;
    let expired = sim.run(manual).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert!(expired.reason.starts_with("Expired:"), "{}", expired.reason);
}

// A failing `dates` rule is a failed try, as on a worker: tried again after the task's backoff
// while retries are left, then failed.
#[tokio::test]
async fn simulator_tries_a_failing_dates_rule_again_while_retries_are_left() {
    let def = custom_definition("UTC", |p| {
        p.task(upstream).dates(panics_on_mid_2030).retries(1).retry_on([Failure::Error]).retry_after(5.minutes());
        p.task(after_four);
    });
    let day = downbeat::date!("2030-06-15");
    let mut sim = Simulator::stubbed(def, day.to_datetime(time!("09:00"))).unwrap();
    sim.set_server_online(false);
    let run = sim.start(upstream, ()).for_date(day).await.unwrap().run_id();
    sim.run_until_idle().await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.queued_because), (RunStatus::Queued, Some(QueuedBecause::BackingOff)));
    let five_past = downbeat::jiff::tz::TimeZone::UTC.to_timestamp(day.to_datetime(time!("09:05"))).unwrap();
    assert_eq!(sim.record(run).unwrap().run_at, five_past);

    sim.advance_to(day.to_datetime(time!("09:05"))).await;
    let failed = sim.run(run).unwrap();
    assert_eq!(failed.status, RunStatus::Failed);
    assert!(failed.reason.contains("boom on 2030-06-15"), "{}", failed.reason);
}

#[tokio::test]
async fn simulator_shows_what_a_run_waits_for() {
    let def = custom_definition("UTC", |p| {
        p.task(upstream);
        p.task(after_four).waits_for(upstream.done_on_same_date());
    });
    let mut sim = Simulator::stubbed(def, monday().to_datetime(time!("09:00"))).unwrap();
    sim.set_server_online(false);
    let waits = sim.start(after_four, ()).for_date(monday()).await.unwrap().run_id();
    sim.run_until_idle().await;
    let reason = "Waiting for upstream to succeed for 2026-11-23; it starts when it has, and expires at 2026-11-24 09:00 \
                  (start_within: 1d).";
    let view = sim.run(waits).unwrap();
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::WaitingForTask)));
    assert_eq!(view.reason, reason);

    sim.advance_to(monday().to_datetime(time!("09:01"))).await;
    sim.start(upstream, ()).for_date(monday()).await.unwrap();
    sim.run_until_idle().await;
    assert_eq!(
        sim.run(waits).unwrap().status,
        RunStatus::Succeeded,
        "a success in another chain ends the wait at once"
    );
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
    let checked = check(custom_definition("Asia/Kolkata", trades)).unwrap();
    assert_eq!(checked.followers_of("count_trades"), ["report_trades"]);
    assert_eq!(checked.leads_to("count_trades"), ["report_trades"]);

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    rt.block_on(async {
        let mut sim =
            Simulator::stubbed(custom_definition("Asia/Kolkata", trades), monday().to_datetime(time!("09:00")))
                .unwrap();
        sim.set_server_online(false);
        sim.stub_ok("count_trades", json!(12));
        sim.run_now("count_trades").await.unwrap();
        sim.run_until_idle().await;
        assert_eq!(sim.runs_of("report_trades")[0].input, Some(json!(12)));
        assert_eq!(sim.runs_of("report_trades")[0].status, RunStatus::Succeeded);

        let started = sim.start("report_trades", json!(3)).for_date(monday()).await.unwrap().run_id();
        sim.run_until_idle().await;
        assert_eq!(sim.run(started).unwrap().status, RunStatus::Succeeded);
    });

    let mut bad =
        Simulator::stubbed(custom_definition("Asia/Kolkata", trades), monday().to_datetime(time!("09:00"))).unwrap();
    bad.set_server_online(false);
    bad.stub_ok("count_trades", json!("twelve"));
    let wrong = panic_text(|| {
        rt.block_on(async {
            bad.run_now("count_trades").await.unwrap();
            bad.run_until_idle().await;
        });
    });
    assert!(wrong.contains("count_trades's output type"), "{wrong}");
}

#[test]
fn an_unknown_name_panics_and_lists_the_names() {
    let checked = check(custom_definition("Asia/Kolkata", trades)).unwrap();
    let message = panic_text(|| {
        checked.followers_of("count_trade");
    });
    assert!(message.starts_with("count_trade is named in no pipeline of this definition; the tasks are "), "{message}");
    assert!(message.contains("count_trades, ") && message.contains("report_trades"), "{message}");

    let schedules = Schedules::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    let message = panic_text(|| {
        schedules.of_task("count_trade");
    });
    assert!(message.contains("the tasks are "), "{message}");
}

#[tokio::test]
async fn run_now_takes_a_handle_and_a_label() {
    let mut sim =
        Simulator::stubbed(custom_definition("Asia/Kolkata", trades), monday().to_datetime(time!("09:00"))).unwrap();
    sim.set_server_online(false);
    sim.stub_ok(count_trades, 5);
    let morning = sim.run_now(count_trades).await.unwrap().run_id();
    let evening = sim.run_now((count_trades, "evening")).await.unwrap().run_id();
    assert_eq!(evening, morning, "same work joins the queued morning run");
    sim.run_until_idle().await;
    assert_eq!(sim.run(morning).unwrap().status, RunStatus::Succeeded);

    let schedules = Schedules::of(custom_definition("Asia/Kolkata", trades)).unwrap();
    assert_eq!(schedules.on((count_trades, "evening"), monday()).unwrap().len(), 1);
    let names = schedules.names();
    let stored = names.iter().find(|name| name.ends_with("_evening")).unwrap();
    assert_eq!(schedules.on(stored.as_str(), monday()).unwrap().len(), 1, "the name it is stored under");

    let message = panic_text(|| {
        let _ = sim.run_now(ping);
    });
    assert!(message.contains("ping has no schedule without a label"), "{message}");
    assert!(message.contains("ping_hourly_ping, ping_weekday_ping"), "{message}");
}
