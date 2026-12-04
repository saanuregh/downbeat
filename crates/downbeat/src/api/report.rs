//! The daily report: each job's recent days, and yesterday's failures and warned runs.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{Days, NaiveDate};
use downbeat_api::Scope;
use downbeat_api::types::{DayReport, FailedRun, JobReport, Report, WarnedRun};
use downbeat_api::with_defaults;
use serde::Deserialize;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::store::report::{self, DayRow};

/// The most days one report covers: the default history kept.
const MAX_DAYS: u32 = 30;
/// The most of yesterday's failures, and of its warned runs, one report lists.
const MAX_LISTED: i64 = 50;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportQuery {
    days: Option<u32>,
}

pub(crate) async fn report(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<ReportQuery>,
) -> Answer<Report> {
    caller.require(Scope::Read)?;
    let days = query.days.unwrap_or(7);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(ApiFailure::bad_request(format!("days must be from 1 to {MAX_DAYS}")));
    }
    let zone = state.registry.zone.name();
    // Today by the database's clock, like every other time rule.
    let today = report::today(&state.pool, zone).await?;
    let yesterday = today - Days::new(1);
    // Yesterday is always read, so jobs that failed then come first even in a one-day report.
    let first = today - Days::new(u64::from(days.max(2) - 1));
    let rows = report::days(&state.pool, zone, first).await?;
    let failed = report::failed_between(&state.pool, zone, (yesterday, today), MAX_LISTED).await?;
    let warned = report::warned_between(&state.pool, zone, (yesterday, today), MAX_LISTED).await?;

    let dates: Vec<NaiveDate> = (0..days).rev().map(|back| today - Days::new(u64::from(back))).collect();
    // Every registered job, and any other job that ran: a removed job's failures still show.
    let mut names: BTreeSet<String> = state.registry.jobs.keys().map(ToString::to_string).collect();
    let window_start = today - Days::new(u64::from(days - 1));
    names.extend(rows.iter().filter(|row| row.day >= window_start).map(|row| row.job_name.clone()));
    let by_day: BTreeMap<(&str, NaiveDate), &DayRow> =
        rows.iter().map(|row| ((row.job_name.as_str(), row.day), row)).collect();
    let failed_on = |job: &str| by_day.get(&(job, yesterday)).map_or(0, |row| row.failed);
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_key(|name| std::cmp::Reverse(failed_on(name)));
    let jobs = names
        .iter()
        .map(|job| {
            with_defaults!(JobReport {
                job: job.clone(),
                days: dates.iter().map(|date| day_report(*date, by_day.get(&(job.as_str(), *date)).copied())).collect(),
            })
        })
        .collect();
    let failed_yesterday = failed
        .into_iter()
        .map(|row| {
            with_defaults!(FailedRun {
                log_link: state.registry.log_link_for(row.run_id),
                run_id: row.run_id,
                job: row.job_name,
                failed_because: row.failed_because,
                reason: row.reason,
                finished_at: row.finished_at,
            })
        })
        .collect();
    let warned_yesterday = warned
        .into_iter()
        .map(|row| {
            with_defaults!(WarnedRun {
                log_link: state.registry.log_link_for(row.run_id),
                run_id: row.run_id,
                job: row.job_name,
                reason: row.reason,
                finished_at: row.finished_at,
            })
        })
        .collect();
    Ok(Json(with_defaults!(Report { zone: zone.to_owned(), days: dates, jobs, failed_yesterday, warned_yesterday })))
}

fn day_report(date: NaiveDate, row: Option<&DayRow>) -> DayReport {
    let Some(row) = row else {
        return with_defaults!(DayReport {
            date,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            cancelled: 0,
            expired: 0,
            warned: 0,
            failure_rate: None,
            median_seconds: None,
            p90_seconds: None,
            longest_seconds: None,
        });
    };
    let decided = row.succeeded + row.failed;
    #[expect(clippy::cast_precision_loss, reason = "a day's run counts are far below 2^52")]
    let failure_rate = (decided > 0).then(|| row.failed as f64 / decided as f64);
    with_defaults!(DayReport {
        date,
        succeeded: row.succeeded,
        failed: row.failed,
        skipped: row.skipped,
        cancelled: row.cancelled,
        expired: row.expired,
        warned: row.warned,
        failure_rate,
        median_seconds: row.median_seconds,
        p90_seconds: row.p90_seconds,
        longest_seconds: row.longest_seconds,
    })
}
