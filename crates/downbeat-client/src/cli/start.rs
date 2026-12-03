//! `downbeat start`: starts a job through the control API and, with `--wait`, waits for its chain.

use std::io::Write;
use std::time::Duration;

use chrono::NaiveDate;
use downbeat_api::types::{ChainView, RunStatus, Started};
use uuid::Uuid;

use super::{Connection, Failure, write_line};
use crate::{Client, Scope};

/// How long `--wait` waits between two reads of the chain.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// The exit status when the wait timed out before the chain finished.
const TIMED_OUT: u8 = 3;

#[derive(clap::Args)]
pub(super) struct StartJob {
    #[command(flatten)]
    connection: Connection,
    /// The run's input, as JSON.
    #[arg(long, value_parser = parse_json)]
    input: Option<serde_json::Value>,
    /// For a dated job: the date the run is for, as YYYY-MM-DD.
    #[arg(long)]
    date: Option<NaiveDate>,
    /// A dry run, for a job that supports one.
    #[arg(long)]
    dry_run: bool,
    /// Wait until no run in the chain is queued or running, print each job's status and reason,
    /// and exit 0 only when none failed, expired or was cancelled.
    #[arg(long)]
    wait: bool,
    /// With `--wait`: give up after this long, such as `90s`, `10m` or `2h`, and exit 3
    /// [default: no limit].
    #[arg(long, value_parser = parse_duration, requires = "wait")]
    wait_timeout: Option<Duration>,
    /// The job's name.
    job: String,
}

pub(super) async fn run(
    start: StartJob,
    scheduler_typed: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let client = start.connection.builder(scheduler_typed)?.scope(Scope::Operate).connect().await?;
    let input = start.input.unwrap_or(serde_json::Value::Null);
    let mut request = client.start(&start.job, &input);
    if let Some(date) = start.date {
        request = request.for_date(date);
    }
    if start.dry_run {
        request = request.dry_run();
    }
    let started = request.send().await?;
    let how = match started {
        Started::Joined(_) => "joined",
        Started::Repeated(_) => "repeated",
        _ => "new",
    };
    write_line(out, &format!("run {} {how}", started.run_id()))?;
    if !start.wait {
        return Ok(0);
    }
    let waiting = wait_for_chain(&client, started.run_id());
    let chain = match start.wait_timeout {
        None => waiting.await?,
        Some(limit) => {
            let Ok(chain) = tokio::time::timeout(limit, waiting).await else {
                let _ = writeln!(err, "error: the chain was still running after {}s", limit.as_secs());
                return Ok(TIMED_OUT);
            };
            chain?
        }
    };
    let mut ended_badly = false;
    for node in &chain.nodes {
        let Some(last) = node.runs.first() else { continue };
        ended_badly |= !matches!(last.status, RunStatus::Succeeded | RunStatus::Skipped);
        write_line(out, &format!("{}: {}: {}", node.job, last.status.as_str(), last.reason))?;
    }
    Ok(u8::from(ended_badly))
}

/// Reads the run's chain every [`POLL_INTERVAL`] until no run in it is queued or running. A read
/// that fails in a way retrying could help, such as a scheduler restarting, is tried again at the
/// next poll; the wait's limit still bounds it.
async fn wait_for_chain(client: &Client, run_id: Uuid) -> Result<ChainView, Failure> {
    let chain_id = loop {
        match client.run(run_id).await {
            Ok(run) => break run.chain_id,
            Err(error) if error.is_transient() => tokio::time::sleep(POLL_INTERVAL).await,
            Err(error) => return Err(error.into()),
        }
    };
    loop {
        match client.chain(chain_id).await {
            Ok(chain) => {
                let unfinished = chain
                    .nodes
                    .iter()
                    .flat_map(|node| &node.runs)
                    .any(|run| matches!(run.status, RunStatus::Queued | RunStatus::Running));
                if !unfinished {
                    return Ok(chain);
                }
            }
            Err(error) if error.is_transient() => {}
            Err(error) => return Err(error.into()),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn parse_json(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(text).map_err(|error| format!("not JSON: {error}"))
}

/// A whole number of seconds, minutes or hours, such as `90s`, `10m` or `2h`; a bare number is
/// seconds.
fn parse_duration(text: &str) -> Result<Duration, String> {
    let (number, unit) = text.find(|c: char| !c.is_ascii_digit()).map_or((text, ""), |at| text.split_at(at));
    let seconds_per_unit = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(format!("{text} is not a duration such as 90s, 10m or 2h")),
    };
    let number: u64 = number.parse().map_err(|_| format!("{text} is not a duration such as 90s, 10m or 2h"))?;
    Ok(Duration::from_secs(number.saturating_mul(seconds_per_unit)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_a_whole_number_with_an_optional_unit() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("10m"), Ok(Duration::from_secs(600)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        for wrong in ["", "s", "1.5m", "-1s", "3d", "1 m"] {
            assert!(parse_duration(wrong).is_err(), "{wrong}");
        }
    }
}
