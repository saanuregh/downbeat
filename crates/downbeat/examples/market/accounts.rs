//! The brokers' accounts: a morning token refresh that branches on how it went, account syncs with
//! one schedule per account that need a fresh token, statements people and services ask for, and
//! token expiry per broker on trading days.

use downbeat::chrono::{Datelike, NaiveDateTime};
use downbeat::prelude::*;

use crate::{Deployment, Market, trading_days};

/// A broker the product holds accounts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub(crate) enum Broker {
    North,
    South,
}

impl std::fmt::Display for Broker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

/// How the morning's token refresh went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub(crate) struct RefreshReport {
    pub(crate) refreshed: u32,
    pub(crate) failed: u32,
}

/// One account at a broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub(crate) struct Account {
    /// The broker that holds the account.
    pub(crate) broker: Broker,
    /// The account's number at that broker.
    pub(crate) id: u32,
}

/// A monthly statement someone asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub(crate) struct Statement {
    /// The account the statement is for.
    pub(crate) account: Account,
    /// The month, as `YYYY-MM`.
    pub(crate) month: String,
}

pub(crate) mod shared {
    downbeat::declare_task!(pub(crate) send_statement: super::Statement);
}

/// The accounts the demo syncs every weekday morning; each refresh covers all three.
const ACCOUNT_IDS: [u32; 3] = [1, 2, 3];

/// Refreshes every account's API token. In the demo one refresh fails on odd days of the month,
/// so the two branches after it take turns, day by day.
#[task]
pub(crate) async fn refresh_token(run: Run) -> TaskResult<RefreshReport> {
    run.progress("asking the brokers for new tokens");
    let failed = run.today().day() % 2;
    Ok(RefreshReport { refreshed: 3 - failed, failed })
}

/// Tells the users whose token could not be refreshed.
#[task]
pub(crate) async fn notify_users(run: Run, report: RefreshReport) -> TaskResult<()> {
    run.progress(format!("telling the users of {} accounts", report.failed));
    Ok(())
}

/// Records that every token was refreshed.
#[task]
pub(crate) async fn confirm_refreshed(run: Run, report: RefreshReport) -> TaskResult<()> {
    run.progress(format!("all {} tokens refreshed", report.refreshed));
    Ok(())
}

/// Copies an account's positions and orders from its broker, one account per broker at a time.
#[task]
pub(crate) async fn sync_account(run: Run, account: Account) -> TaskResult<()> {
    run.progress(format!("syncing account {} at {}", account.id, account.broker));
    Ok(())
}

/// Sends an account's monthly statement. People start it in the console, and services through the
/// RPC with [`shared::send_statement`].
#[task]
async fn send_statement(run: Run, statement: Statement) -> TaskResult<()> {
    run.progress(format!("sending the {} statement of account {}", statement.month, statement.account.id));
    Ok(())
}

/// Expires the day's tokens at a broker after trading ends.
#[task]
async fn expire_tokens(run: Run, broker: Broker) -> TaskResult<()> {
    run.progress(format!("expiring the tokens at {broker}"));
    Ok(())
}

/// Settles the day's trades at a broker, once the broker has closed its books.
#[task]
pub(crate) async fn settle_trades(run: Run, date: ForDate, broker: Broker) -> TaskResult<()> {
    run.progress(format!("settling the trades of {date} at {broker}"));
    Ok(())
}

/// The dates a broker settles: trading days, and for South only Mondays, Wednesdays and Fridays.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes the input by reference")]
pub(crate) fn settlement_days(date: NaiveDate, broker: &Broker) -> bool {
    let settles = match broker {
        Broker::North => true,
        Broker::South => matches!(date.weekday(), Weekday::Mon | Weekday::Wed | Weekday::Fri),
    };
    settles && trading_days(date)
}

/// When a broker's books for a date are closed, in the definition's zone: 16:30 for North, 17:30
/// for South.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes the input by reference")]
pub(crate) fn books_closed(date: NaiveDate, broker: &Broker) -> NaiveDateTime {
    let closed = match broker {
        Broker::North => time!("16:30"),
        Broker::South => time!("17:30"),
    };
    date.and_time(closed)
}

/// Whether some of the morning's token refreshes failed.
fn some_refreshes_failed(report: &RefreshReport) -> bool {
    report.failed > 0
}

/// Whether every one of the morning's token refreshes succeeded.
fn every_refresh_succeeded(report: &RefreshReport) -> bool {
    report.failed == 0
}

/// Monday to Friday, when accounts are synced.
fn weekdays(date: NaiveDate) -> bool {
    !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
}

pub(crate) fn accounts(pipeline: &mut Pipeline<Market>, deployment: Deployment) {
    // The brokers share API keys between deployments, so dev refreshes a minute after production.
    let refreshes = pipeline.task(refresh_token);
    match deployment {
        Deployment::Production => {
            refreshes.schedule(daily_at(time!("07:33")));
        }
        Deployment::Dev => {
            refreshes.schedule(daily_at(time!("07:34")).named("refresh_token_dev"));
        }
    }
    // An if and an else: each link is taken only when its rule holds for the refresh's report. A
    // person can still start either task by hand with any report.
    pipeline.task(notify_users).after(refresh_token.when(some_refreshes_failed));
    pipeline.task(confirm_refreshed).after(refresh_token.when(every_refresh_succeeded));
    pipeline
        .task(sync_account)
        .one_at_a_time_per("broker")
        .schedule(ACCOUNT_IDS.map(|id| {
            daily_at(time!("08:00"))
                .with_input(Account { broker: if id == 3 { Broker::South } else { Broker::North }, id })
                .named(format!("sync_account_{id}"))
                .on(weekdays)
        }))
        .needs(refresh_token.done_within(18.hours()));
    pipeline.task(send_statement);
    // Each broker's dates and ready time depend on the broker, so the dates rule and the not_before
    // function take the input. At
    // 17:00 South's books are not closed yet: that run waits until 17:30. The 20:00 time is a
    // second chance: it makes no run once the date's trades at that broker are settled.
    let brokers = [(Broker::North, "north"), (Broker::South, "south")];
    pipeline.task(settle_trades).dates(settlement_days).not_before(books_closed).schedule(brokers.map(
        |(broker, name)| {
            daily_at([time!("17:00"), time!("20:00")])
                .with_input(broker)
                .named(format!("settle_trades_{name}"))
                .unless_already_done()
        },
    ));
    pipeline.task(expire_tokens).dates(trading_days).schedule(
        brokers
            .map(|(broker, name)| daily_at(time!("15:45")).with_input(broker).named(format!("expire_tokens_{name}"))),
    );
}
