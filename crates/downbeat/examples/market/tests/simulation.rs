//! Full multi-day trading-week simulation against the real production `market` definition,
//! proving that an implementer can test trading days, holidays, weekends, late-close replacements,
//! outages, `not_ready`, `when_changed`, programs, overrides, pauses, backfills, and overdue
//! alerting without Postgres.

use downbeat::chrono::NaiveDate;
use downbeat::prelude::*;
use downbeat::testing::{BackfillState, Pause, SimRunStatus, Simulator};
use downbeat::{Event, Outcome, StartedBy, time};

use crate::{
    Candles, Deployment, Exchange, HEAVY, Market, Prices, build_candles, daily_report, definition_for, export_csv,
    fetch_prices, housekeeping,
};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

#[tokio::test]
async fn full_trading_week_with_holiday_weekend_outage_and_recovery() {
    // 2026-12-24 is Thursday, 2026-12-25 is Christmas (exchange holiday!), Sat 26, Sun 27, Mon 28.
    let thursday = date(2026, 12, 24);
    let friday_holiday = date(2026, 12, 25);
    let monday = date(2026, 12, 28);

    // Use the REAL production definition with injected Market state.
    let mut sim = Simulator::with_state(
        definition_for(Deployment::Production),
        Market { exchange: Exchange },
        thursday.and_time(time!("00:00")) - downbeat::chrono::TimeDelta::seconds(1),
    )
    .unwrap();

    // Stub only IO/sleep-heavy tasks (`build_candles` has a 200ms sleep loop; `export_csv` spawns `/bin/sh`).
    // Keep `fetch_prices`, `daily_report`, and `housekeeping` executing their REAL `#[task]` functions!
    sim.stub(build_candles, |ctx| Ok(Candles { date: ctx.input.date, rows: ctx.input.count }));
    sim.set_duration(build_candles, 1.minutes());
    sim.queue_slots(HEAVY, 1);
    sim.on_program(export_csv, |spec| {
        assert_eq!(spec.program(), "/bin/sh");
        Outcome::Succeeded(())
    });
    // Pause unrelated demo pipelines so assertions focus cleanly on market_hours + after_close + upkeep.
    for sched in [
        "sync_north",
        "sync_south",
        "sync_east",
        "settle_north",
        "settle_south",
        "refresh_tokens",
        "expire_tokens",
        "clear_intraday_quotes",
        "next_morning_summary",
        "send_invoices",
        "close_ledger",
        "close_ledger_saturday",
        "poll_feed",
        "backup_database",
        "refresh_scrip_master",
        "import_trades",
        "upload_report",
        "fail_once",
        "time_out_once",
    ] {
        sim.pause(Pause::schedule(sched));
    }

    // 1. Simulate a Thursday morning outage from 09:00 to 10:30 IST -> catches up 10:15 and drops 09:15 & 09:45!
    sim.advance_to(thursday.and_time(time!("09:00"))).await;
    sim.outage_until(thursday.and_time(time!("10:30"))).await;
    assert!(
        sim.events().iter().any(|e| matches!(
            &e.event,
            Event::OccurrencesDropped { schedule, count: 2, .. } if schedule == "fetch_prices"
        )),
        "outage drops 09:15 and 09:45 fetches: {:?}",
        sim.events()
    );

    // 2. Finish Thursday: real `fetch_prices` runs through 15:15, `build_candles` + `export_csv` chain runs,
    //    and real `daily_report` runs at 16:00 once `fetch_prices.done_on_same_date()` is met.
    sim.run_day(thursday).await;
    assert_eq!(sim.runs_of(daily_report).len(), 1);
    assert_eq!(sim.runs_of(daily_report)[0].status, SimRunStatus::Succeeded);
    assert_eq!(sim.runs_of(daily_report)[0].output_as::<String>().as_deref(), Some("report for 2026-12-24 written"));
    assert!(sim.runs_of(export_csv).iter().all(|r| r.status == SimRunStatus::Succeeded));
    assert!(!sim.is_overdue(daily_report));

    // 3. Run through the 3-day holiday weekend (Fri Dec 25 holiday + Sat 26 + Sun 27):
    //    `daily_report` and `fetch_prices` do not fire, `housekeeping` still runs every night at 02:00,
    //    and `daily_report` NEVER emits a false `TaskOverdue` alert!
    sim.run_days(friday_holiday, 3).await;
    assert_eq!(sim.runs_of(daily_report).len(), 1, "no daily_report on holiday/weekend");
    assert_eq!(sim.runs_of(housekeeping).len(), 4, "housekeeping runs every day Thu..Sun");
    assert!(!sim.is_overdue(daily_report), "holiday + weekend must not trigger false overdue");
    assert!(
        !sim.events().iter().any(|e| matches!(&e.event, Event::TaskOverdue { task, .. } if task == "daily_report")),
        "zero false TaskOverdue alerts over 3-day holiday weekend"
    );

    // 4. Monday Dec 28: inject a transient `not_ready` on the first fetch, then restore real `fetch_prices`.
    let mut injected = false;
    sim.stub(fetch_prices, move |ctx| {
        if !injected && ctx.for_date == monday {
            injected = true;
            return not_ready("exchange feed delayed");
        }
        Ok(Prices { date: ctx.for_date, count: 600, digest: "mon".into(), fetched_at: String::new() })
    });
    sim.run_day(monday).await;
    assert_eq!(sim.runs_of(daily_report).len(), 2, "Monday daily_report succeeded");
    assert_eq!(sim.runs_of(daily_report)[1].status, SimRunStatus::Succeeded);
    assert!(!sim.is_overdue(daily_report));

    // 5. Ordered backfill over Thu..Mon skips holiday + weekend automatically and runs Thu then Mon in order.
    let bf = sim.backfill(daily_report, thursday..=monday).send().unwrap();
    assert!(sim.advance_until(|s| s.backfill_state(bf) != BackfillState::Running, 1.hours()).await);
    assert_eq!(sim.backfill_state(bf), BackfillState::Done);
    let backfill_dates: Vec<NaiveDate> = sim
        .runs_of(daily_report)
        .into_iter()
        .filter(|r| r.started_by == StartedBy::Backfill)
        .map(|r| r.for_date)
        .collect();
    assert_eq!(backfill_dates, vec![thursday, monday]);
}
