//! The brokers' accounts: a morning token refresh that branches on how it went, account syncs with
//! one schedule per account that need a fresh token, statements people ask for, which need their
//! account synced, and token expiry per broker, earlier on a short trading day.

use chrono::{DateTime, Datelike, Utc};
use downbeat::prelude::*;

use crate::{Holidays, ShortDays, trading_days};

/// A broker the product holds accounts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) enum Broker {
    Zerodha,
    AngelBroking,
}

impl std::fmt::Display for Broker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

/// How the morning's token refresh went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct RefreshReport {
    pub(crate) refreshed: u32,
    pub(crate) failed: u32,
}

/// One account at a broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct Account {
    /// The broker that holds the account.
    pub(crate) broker: Broker,
    /// The account's number at that broker.
    pub(crate) id: u32,
}

/// A monthly statement someone asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct Statement {
    /// The account the statement is for.
    pub(crate) account: Account,
    /// The month, as `YYYY-MM`.
    pub(crate) month: String,
}

pub(crate) mod shared {
    downbeat::declare_job!(pub(crate) send_statement: super::Statement);
}

/// The accounts the demo syncs every weekday morning; each refresh covers all three.
const ACCOUNT_IDS: [u32; 3] = [1, 2, 3];

/// Refreshes every account's API token. In the demo one refresh fails on odd days of the month,
/// so the two branches after it take turns, day by day.
#[job]
pub(crate) async fn refresh_token(run: Run) -> JobResult<RefreshReport> {
    run.progress("asking the brokers for new tokens");
    let failed = run.today().day() % 2;
    Ok(RefreshReport { refreshed: 3 - failed, failed })
}

/// Tells the users whose token could not be refreshed.
#[job]
async fn notify_users(run: Run, report: RefreshReport) -> JobResult<()> {
    run.progress(format!("telling the users of {} accounts", report.failed));
    Ok(())
}

/// Records that every token was refreshed.
#[job]
async fn confirm_refreshed(run: Run, report: RefreshReport) -> JobResult<()> {
    run.progress(format!("all {} tokens refreshed", report.refreshed));
    Ok(())
}

/// Copies an account's positions and orders from its broker, one account per broker at a time.
#[job(one_per = broker)]
pub(crate) async fn sync_account(run: Run, account: Account) -> JobResult<()> {
    run.progress(format!("syncing account {} at {}", account.id, account.broker));
    Ok(())
}

/// Sends an account's monthly statement. People start it; it needs the account synced first.
#[job(serves = shared::send_statement)]
async fn send_statement(run: Run, statement: Statement) -> JobResult<()> {
    run.progress(format!("sending the {} statement of account {}", statement.month, statement.account.id));
    Ok(())
}

/// Expires the day's tokens at a broker after trading ends.
#[job(dates = trading_days)]
async fn expire_tokens(run: Run, broker: Broker) -> JobResult<()> {
    run.progress(format!("expiring the tokens at {broker}"));
    Ok(())
}

/// Settles the day's trades at a broker, once the broker has closed its books.
#[job(dates = settlement_days, not_before = books_closed)]
async fn settle_trades(run: Run, date: ForDate, broker: Broker) -> JobResult<()> {
    run.progress(format!("settling the trades of {date} at {broker}"));
    Ok(())
}

/// The dates a broker settles: trading days, and for Angel Broking only Mondays, Wednesdays and
/// Fridays.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes the input by reference")]
pub(crate) fn settlement_days(date: NaiveDate, broker: &Broker, holidays: &Holidays) -> DateIs {
    match (trading_days(date, holidays), broker) {
        (DateIs::Open, Broker::AngelBroking)
            if !matches!(date.weekday(), Weekday::Mon | Weekday::Wed | Weekday::Fri) =>
        {
            DateIs::Off("Angel Broking settles on Mondays, Wednesdays and Fridays".into())
        }
        (is, _) => is,
    }
}

/// When a broker's books for a date are closed: 16:30 in Mumbai for Zerodha, 17:30 for Angel
/// Broking.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes the input by reference")]
pub(crate) fn books_closed(date: NaiveDate, broker: &Broker, _holidays: &Holidays) -> Option<DateTime<Utc>> {
    let utc_hour = match broker {
        Broker::Zerodha => 11,
        Broker::AngelBroking => 12,
    };
    date.and_hms_opt(utc_hour, 0, 0).map(|closed| closed.and_utc())
}

/// On a short trading day the market closes 90 minutes early, so the day's tokens expire 90
/// minutes early too.
pub(crate) fn short_days(date: NaiveDate, short: &ShortDays) -> Day {
    if short.0.contains(&date) { Day::Earlier(90.minutes()) } else { Day::Normal }
}

/// Whether some of the morning's token refreshes failed.
fn some_refreshes_failed(report: &RefreshReport) -> bool {
    report.failed > 0
}

/// Whether every one of the morning's token refreshes succeeded.
fn every_refresh_succeeded(report: &RefreshReport) -> bool {
    report.failed == 0
}

pub(crate) fn accounts(pipeline: &mut Pipeline) {
    // The brokers share API keys between environments, so dev refreshes a minute after production.
    pipeline
        .job(refresh_token)
        .schedule(daily_at(["07:33"]).expire_after(1.hours()).varies_in(["dev"], |s| s.shifted(1.minutes())));
    pipeline.job(notify_users).after(refresh_token).only_if(some_refreshes_failed);
    pipeline.job(confirm_refreshed).after(refresh_token).only_if(every_refresh_succeeded);
    pipeline
        .job(sync_account)
        .schedules(ACCOUNT_IDS.map(|id| {
            daily_at(["08:00"])
                .on_weekdays([Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri])
                .named(&format!("sync_account_{id}"))
                .input(move |_| Account { broker: if id == 3 { Broker::AngelBroking } else { Broker::Zerodha }, id })
        }))
        .needs(refresh_token.done_within(18.hours()));
    pipeline.job(send_statement).needs(sync_account.done_for(|s: &Statement| s.account.clone()).or_fail());
    // Each broker's dates and ready time depend on the broker, so the rules take the input. At
    // 17:00 Angel Broking's books are not closed yet: that run waits until 17:30.
    pipeline
        .job(settle_trades)
        .schedules(daily_at(["17:00", "20:00"]).for_each_input([Broker::Zerodha, Broker::AngelBroking]));
    pipeline
        .job(expire_tokens)
        .schedules(daily_at(["15:45"]).day_rule(short_days).for_each_input([Broker::Zerodha, Broker::AngelBroking]));
}
