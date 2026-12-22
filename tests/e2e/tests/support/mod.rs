//! What every end-to-end test needs: a fresh database, the product running as real processes, and
//! a way to wait for a run to finish.

#![allow(dead_code, unreachable_pub)]

mod app;
pub mod console;
mod database;
mod process;
pub mod rpc;
pub mod schedules;
pub mod vanishing;
mod waiting;

use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::{Text, echo};
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::{Offset, TimeZone};
use uuid::Uuid;

pub use app::*;
pub use console::{Console, fresh_local_console, local_console};
pub use database::*;
pub use process::*;
pub use waiting::*;

pub const SOON: Duration = Duration::from_secs(20);

/// A sleep before a check that nothing more happens, with no state to wait for, takes its length
/// from the test product's lease.
pub use downbeat_e2e::LEASE;

/// The date `text` names, such as `"2030-01-07"`, for dates the test holds in variables;
/// `downbeat::date!` covers literals.
pub fn date(text: &str) -> Date {
    text.parse().unwrap()
}

/// Today's date in UTC.
pub fn utc_today() -> Date {
    utc_date(Timestamp::now())
}

/// The UTC calendar date of `at`.
pub fn utc_date(at: Timestamp) -> Date {
    TimeZone::UTC.to_datetime(at).date()
}

/// The UTC instant of `date` at `time`.
pub fn utc_at(date: Date, time: Time) -> Timestamp {
    Offset::UTC.to_timestamp(date.to_datetime(time)).unwrap()
}

/// Midnight (00:00:00) UTC on `date`.
pub fn utc_midnight(date: Date) -> Timestamp {
    utc_at(date, Time::MIN)
}

/// The latest odd date on or before this one: the latest date of the test product's `odd_days`
/// rule, such as `dated_child`'s default date for today (the test product's zone is UTC).
pub fn latest_odd_on_or_before(mut day: Date) -> Date {
    while day.day() % 2 == 0 {
        day = day.yesterday().unwrap();
    }
    day
}

/// A free local port that no other test in this process has been given.
///
/// Asking the OS for port 0 and passing the number on is racy: the port is free again the moment
/// the probe closes, and a test running alongside may be handed the same one before the program
/// it starts binds it. So each test process walks its own range, and each candidate is checked
/// free before use. The ranges stay below 32768, where Linux starts handing out ports for
/// outgoing connections, so no connection made meanwhile can take the port either.
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let base = 20_000 + (std::process::id() % 120) * 100;
    for _ in 0..100 {
        let candidate = u16::try_from(base + NEXT.fetch_add(1, Ordering::Relaxed) % 100).unwrap();
        if std::net::TcpListener::bind(("127.0.0.1", candidate)).is_ok() {
            return candidate;
        }
    }
    panic!("no free port in 127.0.0.1:{base}..{}; something else holds the whole range", base + 100);
}

/// Runs `command` until it exits, with a time limit, panicking with `stuck` past it; its exit
/// status and what it wrote to standard error.
pub fn run_to_exit(mut command: Command, stuck: &str) -> (ExitStatus, String) {
    let mut process =
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().expect("the test app starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = process.kill();
            let _ = process.wait();
            panic!("{stuck}");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut process.stderr.take().unwrap(), &mut stderr).unwrap();
    (status, stderr)
}

/// Starts `echo` with this text through the in-app client; returns the run.
pub async fn queued_echo(client: &InAppClient, text: &str) -> Uuid {
    client.start(echo, Text { text: text.into() }).await.unwrap().run_id()
}
