//! The market's chains: what a success starts, with what input and on which dates, and why a task
//! does not start. No database, and no real task function is called: `Simulator::stubbed` plays
//! out the chains from stubbed outputs, and `check` inspects the link graph.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use downbeat::jiff::civil::Date;
use downbeat::rpc::types::{QueuedBecause, RunStatus, RunView};
use downbeat::testing::{Pause, SimNoRunBecause, Simulator, check};
use downbeat::time;
use serde::de::DeserializeOwned;

use super::{date, utc};
use crate::accounts::{Broker, RefreshReport, confirm_refreshed, notify_users, refresh_token, settle_trades};
use crate::reports::{close_ledger, day_digest, day_report, export_ledger};
use crate::{Candles, Deployment, Prices, build_candles, definition_for, export_csv, fetch_prices};

fn input_of<T: DeserializeOwned>(run: &RunView) -> T {
    serde_json::from_value(run.input.clone().expect("run has input")).expect("decode run input")
}

fn manual(at: impl downbeat::WindowTime) -> Simulator {
    let mut sim = Simulator::stubbed(definition_for(Deployment::Production), at).unwrap();
    sim.set_server_online(false);
    sim
}

fn prices(date: Date, count: u32) -> Prices {
    Prices { date, count, digest: format!("{count:x}"), fetched_at: String::new() }
}

#[tokio::test]
async fn a_fetch_starts_its_candles_and_the_candles_start_the_day_s_reports() {
    let monday = date(2026, 11, 23);
    let mut sim = manual(monday.to_datetime(time!("10:15")));
    let fetched = prices(monday, 600);
    sim.stub_ok(fetch_prices, fetched.clone());
    sim.stub_ok(build_candles, Candles { date: monday, rows: 60 });

    sim.run_now("fetch_prices").await.unwrap();
    sim.run_until_idle().await;

    let candles = &sim.runs_of(build_candles)[0];
    assert_eq!(candles.status, RunStatus::Succeeded);
    assert_eq!(input_of::<Prices>(candles), fetched, "a plain link hands over the output");

    let digest = &sim.runs_of(day_digest)[0];
    assert_eq!(digest.status, RunStatus::Succeeded);
    assert_eq!(input_of::<u32>(digest), 600, ".map(price_count) hands over the count");
    assert_eq!(sim.runs_of(export_csv)[0].status, RunStatus::Succeeded);
    assert_eq!(sim.runs_of("refresh_cache")[0].status, RunStatus::Succeeded);
    assert_eq!(sim.runs_of(day_report)[0].status, RunStatus::Queued, "the day report waits for the close");
}

#[tokio::test]
async fn the_ledger_closes_every_day_and_is_exported_only_for_trading_days() {
    let saturday = date(2026, 11, 21);
    let mut sim = manual(saturday.to_datetime(time!("23:30")));
    sim.run_now("close_ledger").await.unwrap();
    sim.run_until_idle().await;
    let weekend_export = &sim.runs_of(export_ledger)[0];
    assert_eq!(weekend_export.status, RunStatus::Skipped);
    assert_eq!(weekend_export.reason, "Skipped: 2026-11-21 is not one of trading_days.");

    let monday = date(2026, 11, 23);
    sim.advance_to(monday.to_datetime(time!("23:30"))).await;
    sim.run_now("close_ledger").await.unwrap();
    sim.run_until_idle().await;
    let weekday_export = &sim.runs_of(export_ledger)[1];
    assert_eq!(weekday_export.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn a_refresh_with_failures_tells_the_users_and_one_without_confirms() {
    let monday = date(2026, 11, 23);
    let mut sim = manual(monday.to_datetime(time!("07:33")));
    sim.stub_ok(refresh_token, RefreshReport { refreshed: 2, failed: 1 });
    sim.run_now("refresh_token").await.unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.runs_of(notify_users)[0].status, RunStatus::Succeeded);
    assert_eq!(sim.runs_of(confirm_refreshed)[0].status, RunStatus::Skipped);
    assert_eq!(
        sim.runs_of(confirm_refreshed)[0].reason,
        "Skipped: after refresh_token, every_refresh_succeeded was false."
    );

    sim.stub_ok(refresh_token, RefreshReport { refreshed: 3, failed: 0 });
    sim.start(refresh_token, ()).for_date(monday).await.unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.runs_of(confirm_refreshed)[1].status, RunStatus::Succeeded);
    assert_eq!(sim.runs_of(notify_users)[1].status, RunStatus::Skipped);
    assert_eq!(sim.runs_of(notify_users)[1].reason, "Skipped: after refresh_token, some_refreshes_failed was false.");
}

#[tokio::test]
async fn the_day_digest_waits_for_both_the_prices_and_the_candles() {
    let monday = date(2026, 11, 23);
    let mut sim = manual(monday.to_datetime(time!("10:15")));
    sim.stub_ok(fetch_prices, prices(monday, 600));
    sim.stub_ok(build_candles, Candles { date: monday, rows: 60 });
    sim.pause(Pause::task(build_candles)).unwrap();

    sim.run_now("fetch_prices").await.unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.runs_of(build_candles)[0].status, RunStatus::Queued);
    assert!(sim.runs_of(day_digest).is_empty(), "day_digest waits until build_candles finishes in this chain");

    sim.resume(Pause::task(build_candles)).unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.runs_of(day_digest)[0].status, RunStatus::Succeeded);
}

#[tokio::test]
async fn the_day_report_waits_for_the_close_and_is_pointless_the_next_morning() {
    let monday = date(2026, 11, 23);
    let mut sim = manual(monday.to_datetime(time!("10:15")));
    sim.stub_ok(fetch_prices, prices(monday, 600));
    sim.stub_ok(build_candles, Candles { date: monday, rows: 60 });
    sim.run_now("fetch_prices").await.unwrap();
    sim.run_until_idle().await;

    // 15:30 in Kolkata is 10:00 UTC.
    let close = utc(2026, 11, 23, 10, 0);
    let report = &sim.runs_of(day_report)[0];
    assert_eq!((report.status, report.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
    assert_eq!(sim.record(report.run_id).unwrap().run_at, close);
    assert_eq!(
        report.reason,
        "Waiting until 2026-11-23 15:30, the earliest 2026-11-23's run may start (market_close)."
    );

    sim.advance_to(monday.to_datetime(time!("15:31"))).await;
    assert_eq!(sim.run(report.run_id).unwrap().status, RunStatus::Succeeded);

    // Tuesday's candles are built only on Wednesday morning, after Tuesday's report is worth writing.
    let tuesday = date(2026, 11, 24);
    sim.advance_to(date(2026, 11, 25).to_datetime(time!("10:00"))).await;
    sim.stub_ok(fetch_prices, prices(tuesday, 3_750));
    sim.stub_ok(build_candles, Candles { date: tuesday, rows: 375 });
    sim.start(fetch_prices, ()).for_date(tuesday).await.unwrap();
    sim.run_until_idle().await;
    let late = &sim.runs_of(day_report)[1];
    assert_eq!(late.status, RunStatus::Expired);
    assert_eq!(late.reason, "Expired: its latest start for 2026-11-24 was 2026-11-25 09:00 (next_morning).");
}

#[tokio::test]
async fn candles_are_built_again_only_when_the_prices_changed() {
    let monday = date(2026, 11, 23);
    let mut sim = Simulator::stubbed(definition_for(Deployment::Production), monday.to_datetime(time!("10:14")))
        .unwrap()
        .only_pipelines(["market_hours"]);
    let step = Arc::new(AtomicUsize::new(0));
    let step_for_stub = Arc::clone(&step);
    sim.stub(fetch_prices, move |_| {
        Ok(match step_for_stub.fetch_add(1, Ordering::SeqCst) {
            0 => prices(monday, 600),
            1 => Prices { fetched_at: "a later fetch".into(), ..prices(monday, 600) },
            _ => prices(monday, 1_200),
        })
    });
    sim.stub_ok(build_candles, Candles { date: monday, rows: 60 });

    sim.advance_to(monday.to_datetime(time!("11:16"))).await;
    let runs = sim.runs_of(build_candles);
    assert_eq!(runs.len(), 3, "{}", sim.timeline());
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    assert_eq!(runs[1].status, RunStatus::Skipped);
    assert_eq!(runs[1].reason, "Skipped: what fetch_prices handed over is unchanged since the run at 10:15.");
    assert_eq!(runs[2].status, RunStatus::Succeeded);
}

#[tokio::test]
async fn settling_at_20_00_makes_no_run_once_the_17_00_run_has_settled_the_date() {
    let monday = date(2026, 11, 23);
    let mut sim = Simulator::stubbed(definition_for(Deployment::Production), monday.to_datetime(time!("16:59")))
        .unwrap()
        .only_pipelines(["accounts"]);
    // Keep South paused across 17:00 so only North settles early, then South settles at 20:00.
    sim.pause_until(Pause::schedule("settle_trades_south"), monday.to_datetime(time!("19:00"))).unwrap();

    sim.advance_to(monday.to_datetime(time!("20:01"))).await;
    let runs = sim.runs_of(settle_trades);
    assert_eq!(runs.len(), 2, "{}", sim.timeline());
    assert_eq!(input_of::<Broker>(&runs[0]), Broker::North);
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    assert_eq!(input_of::<Broker>(&runs[1]), Broker::South, "South has not settled yet");
    assert_eq!(runs[1].status, RunStatus::Succeeded);
    assert!(
        sim.no_runs()
            .iter()
            .any(|no_run| no_run.schedule == "settle_trades_north" && no_run.because == SimNoRunBecause::AlreadyDone),
        "20:00 North occurrence should be skipped as AlreadyDone: {:?}",
        sim.no_runs()
    );
}

#[test]
fn what_each_task_starts() {
    let checked = check(definition_for(Deployment::Production)).unwrap();
    assert_eq!(checked.followers_of(fetch_prices), ["build_candles", "day_digest", "day_report"]);
    assert_eq!(checked.followers_of(build_candles), ["day_digest", "day_report", "export_csv", "refresh_cache"]);
    assert_eq!(checked.followers_of(close_ledger), ["export_ledger"]);
    assert_eq!(
        checked.leads_to(fetch_prices),
        ["build_candles", "day_digest", "day_report", "export_csv", "refresh_cache"]
    );
    assert_eq!(checked.leads_to(export_ledger), Vec::<&str>::new());
}
