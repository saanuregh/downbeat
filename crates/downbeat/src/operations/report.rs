//! The daily report: each task's recent days, and yesterday's failures, expiries that need
//! attention, and warned runs.

use std::collections::{BTreeMap, BTreeSet};

use crate::rpc::types::{DayReport, ExpiredRun, FailedRun, Report, TaskReport, WarnedRun};
use jiff::Span;
use jiff::civil::Date;

use super::{Error, Operations};
use crate::store::report::{self, DayRow};

/// The most days one report covers: the default history kept.
const MAX_DAYS: u32 = 30;
/// The most of yesterday's failures, of its expiries, and of its warned runs, one report lists.
pub(crate) const MAX_LISTED: i64 = 50;

/// The report over the last `days` days (7 when not given), today included.
pub(crate) async fn report(ops: &Operations, days: Option<u32>) -> Result<Report, Error> {
    let days = days.unwrap_or(7);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(Error::BadRequest(format!("days must be from 1 to {MAX_DAYS}")));
    }
    let zone = ops.registry.zone.name();
    // Today by the database's clock, like every other time rule.
    let today = report::today(&ops.pool, zone).await?;
    let yesterday = today.saturating_sub(Span::new().days(1));
    // Yesterday is always read, so tasks that failed or expired then come first even in a one-day
    // report.
    let first = today.saturating_sub(Span::new().days(i64::from(days.max(2) - 1)));
    let rows = report::days(&ops.pool, zone, first).await?;
    let failed = report::failed_between(&ops.pool, zone, (yesterday, today), MAX_LISTED).await?;
    let expired = report::expired_between(&ops.pool, zone, (yesterday, today), MAX_LISTED).await?;
    let warned = report::warned_between(&ops.pool, zone, (yesterday, today), MAX_LISTED).await?;

    let dates: Vec<Date> =
        (0..days).rev().map(|back| today.saturating_sub(Span::new().days(i64::from(back)))).collect();
    // Every registered task, and any other task that ran: a removed task's failures still show.
    let mut names: BTreeSet<String> = ops.registry.tasks.keys().map(ToString::to_string).collect();
    let window_start = today.saturating_sub(Span::new().days(i64::from(days - 1)));
    names.extend(rows.iter().filter(|row| row.day >= window_start).map(|row| row.task_name.clone()));
    let by_day: BTreeMap<(&str, Date), &DayRow> =
        rows.iter().map(|row| ((row.task_name.as_str(), row.day), row)).collect();
    let attention_on =
        |task: &str| by_day.get(&(task, yesterday)).map_or((0, 0), |row| (row.failed, row.expired_needing_attention));
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_key(|name| std::cmp::Reverse(attention_on(name)));
    let tasks = names
        .iter()
        .map(|task| TaskReport {
            task: task.clone(),
            days: dates.iter().map(|date| day_report(*date, by_day.get(&(task.as_str(), *date)).copied())).collect(),
        })
        .collect();
    let failed_yesterday = failed
        .into_iter()
        .map(|row| FailedRun {
            log_link: ops.registry.log_link_for(row.run_id),
            run_id: row.run_id,
            task: row.task_name,
            failed_because: row.failed_because,
            reason: row.reason,
            finished_at: row.finished_at,
        })
        .collect();
    let expired_yesterday = expired
        .into_iter()
        .map(|row| ExpiredRun {
            log_link: ops.registry.log_link_for(row.run_id),
            run_id: row.run_id,
            task: row.task_name,
            reason: row.reason,
            finished_at: row.finished_at,
        })
        .collect();
    let warned_yesterday = warned
        .into_iter()
        .map(|row| WarnedRun {
            log_link: ops.registry.log_link_for(row.run_id),
            run_id: row.run_id,
            task: row.task_name,
            reason: row.reason,
            finished_at: row.finished_at,
        })
        .collect();
    Ok(Report { zone: zone.to_owned(), days: dates, tasks, failed_yesterday, expired_yesterday, warned_yesterday })
}

fn day_report(date: Date, row: Option<&DayRow>) -> DayReport {
    let Some(row) = row else {
        return DayReport {
            date,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            cancelled: 0,
            expired: 0,
            expired_needing_attention: 0,
            warned: 0,
            failure_rate: None,
            median_seconds: None,
            p90_seconds: None,
            longest_seconds: None,
        };
    };
    let decided = row.succeeded + row.failed;
    #[expect(clippy::cast_precision_loss, reason = "a day's run counts are far below 2^52")]
    let failure_rate = (decided > 0).then(|| row.failed as f64 / decided as f64);
    DayReport {
        date,
        succeeded: row.succeeded,
        failed: row.failed,
        skipped: row.skipped,
        cancelled: row.cancelled,
        expired: row.expired,
        expired_needing_attention: row.expired_needing_attention,
        warned: row.warned,
        failure_rate,
        median_seconds: row.median_seconds,
        p90_seconds: row.p90_seconds,
        longest_seconds: row.longest_seconds,
    }
}
