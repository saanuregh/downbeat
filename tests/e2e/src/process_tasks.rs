//! Tasks for tests of child processes, programs and stopping.

use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{AppState, Number, Text, shell};

/// An output whose decoding panics for the text `panic`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Touchy {
    #[serde(deserialize_with = "touchy_text")]
    pub text: String,
}

fn touchy_text<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    assert!(text != "panic", "this output panics on purpose when it is decoded");
    Ok(text)
}

/// Returns its input's text as a `Touchy`, or fails for `fail`, so a test can mark the failed run
/// as succeeded with an output that panics when it is decoded.
#[task]
pub async fn touchy_output(_run: Run, input: Text) -> TaskResult<Touchy> {
    if input.text == "fail" {
        return fail("told to fail");
    }
    Ok(Touchy { text: input.text })
}

/// Its condition panics for the text `panic`.
#[task]
pub async fn panics_when_tested(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn calm(input: &Text) -> bool {
    assert!(input.text != "panic", "this condition panics on purpose");
    true
}

/// Returns its input; its link to `keeps_its_number` maps it to the id of the process the
/// adapter runs in.
#[task]
pub async fn starts_a_mapped_link(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// The id of the process the link's adapter runs in, whatever the parent handed over.
fn process_id(_: Number) -> Number {
    Number { n: i64::from(std::process::id()) }
}

#[task]
pub async fn keeps_its_number(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Starts a helper that ignores SIGTERM, writes `<helper pid> <own pid> <own process group>` to
/// the file its input names, then runs past its one-second timeout. Only killing the child's
/// process group ends the helper.
#[task]
pub async fn function_times_out_with_a_helper(_run: Run, input: Text) -> TaskResult<()> {
    #[expect(clippy::zombie_processes, reason = "the helper must outlive this call until its group is killed")]
    let helper = std::process::Command::new("/bin/sh")
        .args(["-c", "trap '' TERM; exec sleep 300"])
        .spawn()
        .expect("the helper starts");
    let stat = std::fs::read_to_string("/proc/self/stat").expect("its own process status");
    // The fields after the command name, which is in parentheses, start with state, parent, group.
    let group = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(2)).unwrap_or("?");
    std::fs::write(&input.text, format!("{} {} {group}", helper.id(), std::process::id()))
        .expect("the file is written");
    tokio::time::sleep(Duration::from_secs(300)).await;
    Ok(())
}

/// Starts a helper in the background, writes its id to the file its input names, and exits 0.
#[task]
pub async fn leaves_a_helper(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(shell(r#"sleep 300 & echo $! > "$PID_FILE""#).env("PID_FILE", input.text)).await
}

/// Writes 40 000 bytes of `a`, then a line `the end`, to standard error, and exits 1.
#[task]
pub async fn long_stderr(run: Run) -> TaskResult<()> {
    run.run_program(shell("head -c 40000 /dev/zero | tr '\\0' a >&2; echo >&2; echo 'the end' >&2; exit 1")).await
}

/// Prints its secret and the definition's secret to standard error, the first so that the
/// 16 KiB cut falls inside it, and fails.
#[task]
pub async fn tells_secrets(run: Run) -> TaskResult<()> {
    run.run_program(
        shell(
            "echo \"the definition's secret is $E2E_DEFINITION_SECRET\" >&2; echo \"$E2E_SECRET\" >&2; \
             head -c 16372 /dev/zero | tr '\\0' b >&2; echo >&2; exit 1",
        )
        .pass_secret_env(["E2E_SECRET"]),
    )
    .await
}

/// Times out after a second, then takes two seconds to clean up, writing the file it is given: its
/// own grace of three seconds lets it finish, where the definition's one second would not.
#[task]
pub async fn cleans_up_slowly(run: Run, input: Text) -> TaskResult<()> {
    run.until_asked_to_stop().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    std::fs::write(&input.text, "cleaned up").map_err(|error| TaskError::from(error.to_string()))?;
    Ok(())
}

/// The same as `cleans_up_slowly`, for a program step. Its grace is longer than the test
/// product's `shutdown_within`, so `check` warns about it.
#[task]
pub async fn program_cleans_up_slowly(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(
        shell("trap 'sleep 2; echo cleaned up > \"$CLEANUP_FILE\"; exit 0' TERM; sleep 60 & wait")
            .env("CLEANUP_FILE", input.text),
    )
    .await
}

/// Times out after a second, then takes eight seconds to clean up, writing the file it is given. Its
/// grace of twenty seconds is far past the test product's lease, so only a lease lost during the
/// grace can cut the cleanup short.
#[task]
pub async fn cleans_up_for_long(run: Run, input: Text) -> TaskResult<()> {
    run.until_asked_to_stop().await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    std::fs::write(&input.text, "cleaned up").map_err(|error| TaskError::from(error.to_string()))?;
    Ok(())
}

/// The same as `cleans_up_for_long`, for a program step.
#[task]
pub async fn program_cleans_up_for_long(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(
        shell("trap 'sleep 8; echo cleaned up > \"$CLEANUP_FILE\"; exit 0' TERM; sleep 60 & wait")
            .env("CLEANUP_FILE", input.text),
    )
    .await
}

/// The files `ticks_and_checkpoints` writes its count to and waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct TickFiles {
    pub count: String,
    pub checkpoint_after: String,
}

/// Writes a count that grows every tenth of a second to the `count` file, from its start, replacing
/// the file whole each time; once the `checkpoint_after` file exists stores a checkpoint, then waits
/// a minute.
#[task]
pub async fn ticks_and_checkpoints(run: Run, input: TickFiles) -> TaskResult<()> {
    let count_file = input.count.clone();
    tokio::spawn(async move {
        let partial = format!("{count_file}.partial");
        let mut count: u64 = 0;
        loop {
            if std::fs::write(&partial, count.to_string()).is_ok() {
                let _ = std::fs::rename(&partial, &count_file);
            }
            count += 1;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    while !std::path::Path::new(&input.checkpoint_after).exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    run.checkpoint(&"stored").await?;
    tokio::time::sleep(Duration::from_secs(60)).await;
    Ok(())
}

/// Succeeds when the definition-wide variable `E2E_SHARED` reached it as `shared`, and otherwise
/// fails, saying what it got.
#[task]
pub async fn tells_shared(run: Run) -> TaskResult<()> {
    run.run_program(shell(r#"[ "$E2E_SHARED" = shared ] || { echo "E2E_SHARED is '$E2E_SHARED'" >&2; exit 1; }"#)).await
}

/// Its program step sleeps for a minute.
#[task]
pub async fn sleeps_a_minute(run: Run) -> TaskResult<()> {
    run.run_program(shell("exec sleep 60")).await
}

/// An input that panics at one stage of being started, by its `stage`: `decode` when it is
/// decoded, `identity` when it is hashed. Any other stage is harmless. Its `TaskData` is written by
/// hand, so it lists its fields itself, as `one_at_a_time_per` needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fragile {
    #[serde(deserialize_with = "fragile_stage")]
    pub stage: String,
    pub account: String,
}

fn fragile_stage<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    let stage = String::deserialize(deserializer)?;
    assert!(stage != "decode", "this input panics on purpose when it is decoded");
    Ok(stage)
}

impl TaskData for Fragile {
    fn identity(&self) -> serde_json::Value {
        assert!(self.stage != "identity", "this input panics on purpose when it is hashed");
        serde_json::to_value(self).unwrap_or_default()
    }

    fn shape() -> downbeat::Shape {
        downbeat::Shape::with_fields(
            "Fragile",
            vec![downbeat::FieldShape::new("stage", "String"), downbeat::FieldShape::new("account", "String")],
        )
    }
}

/// One at a time per account, so starting it reads its input's `one_at_a_time_per` field from the stored input.
#[task]
pub async fn takes_fragile(_run: Run, input: Fragile) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

/// More than the four MiB a message from the child may hold.
const OVER_A_MESSAGE: usize = 5 * 1024 * 1024;

/// Names a program with an argument far longer than Linux accepts, so it cannot be started.
#[task]
pub async fn names_a_huge_program(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("/bin/sh").arg("x".repeat(OVER_A_MESSAGE))).await
}

/// Reports a progress line too large for one message, then fails with an error as large for the
/// text `fail`, or succeeds.
#[task]
pub async fn says_too_much(run: Run, input: Text) -> TaskResult<()> {
    run.progress("p".repeat(OVER_A_MESSAGE));
    if input.text == "fail" {
        return fail("e".repeat(OVER_A_MESSAGE));
    }
    Ok(())
}

/// The kind of runtime the function runs on, and how many threads its process has.
#[task]
pub async fn tells_its_runtime(_run: Run) -> TaskResult<Text> {
    let flavor = format!("{:?}", tokio::runtime::Handle::current().runtime_flavor());
    Ok(Text { text: flavor })
}

/// The names of the `DOWNBEAT_` variables its process sees, sorted and comma-separated.
#[task]
pub async fn names_its_downbeat_variables(_run: Run) -> TaskResult<Text> {
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| name.starts_with("DOWNBEAT_"))
        .collect();
    names.sort();
    Ok(Text { text: names.join(",") })
}

/// Tries to connect an `InAppClient` to the database its input names, from inside its own run, and
/// answers why it could not.
#[task]
pub async fn connects_an_in_app_client(_run: Run, input: Text) -> TaskResult<Text> {
    match downbeat::InAppClient::connect(crate::definition, input.text.as_str()).await {
        Ok(_) => fail_without_retry("connected an InAppClient inside a task"),
        Err(error) => Ok(Text { text: error.to_string() }),
    }
}

/// Reads the child's worker-socket descriptor from its initial `execve` environment, since
/// `downbeat` removes `DOWNBEAT_CHILD_FD` from `std::env` at child startup.
pub(crate) fn child_socket_fd() -> libc::c_int {
    let environ = std::fs::read("/proc/self/environ").expect("its own initial environment");
    environ
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"DOWNBEAT_CHILD_FD="))
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| value.parse().ok())
        .expect("DOWNBEAT_CHILD_FD in initial environment")
}

/// Writes a message its worker cannot read straight onto the child's socket, then waits for the
/// worker to kill it.
#[task]
pub async fn sends_a_broken_message(_run: Run) -> TaskResult<()> {
    let fd = child_socket_fd();
    // A frame of five bytes that are not JSON.
    let frame = [0, 0, 0, 5, b'o', b'o', b'p', b's', b'!'];
    // SAFETY: `fd` is the child's socket to its worker, open while the child runs; `write` only
    // sends these bytes on it.
    #[allow(unsafe_code)]
    let written = unsafe { libc::write(fd, frame.as_ptr().cast(), frame.len()) };
    assert_eq!(written, 9, "the frame was written whole");
    tokio::time::sleep(Duration::from_secs(60)).await;
    Ok(())
}

/// A week after the date.
fn within_a_week(date: Date) -> civil::DateTime {
    date.saturating_add(7.days()).at(0, 0, 0, 0)
}

/// Has a timeout that never comes, so it may start until its `finish_by` itself.
#[task]
pub async fn has_no_deadline(_run: Run) -> TaskResult<()> {
    Ok(())
}

pub(crate) fn process_rules_tasks(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(tells_its_runtime);
    pipeline.task(names_its_downbeat_variables);
    pipeline.task(connects_an_in_app_client);
    pipeline.task(touchy_output);
    pipeline.task(panics_when_tested).accepts(calm);
    pipeline.task(leaves_a_helper);
    pipeline.task(long_stderr);
    pipeline.task(tells_secrets);
    pipeline.task(tells_shared);
    pipeline.task(cleans_up_slowly).timeout(1.seconds()).time_to_stop(3.seconds());
    pipeline.task(program_cleans_up_slowly).timeout(1.seconds()).time_to_stop(8.seconds());
    pipeline.task(cleans_up_for_long).timeout(1.seconds()).time_to_stop(20.seconds());
    pipeline.task(program_cleans_up_for_long).timeout(1.seconds()).time_to_stop(20.seconds());
    pipeline.task(ticks_and_checkpoints);
    pipeline.task(sleeps_a_minute);
    pipeline.task(function_times_out_with_a_helper).timeout(1.seconds());
    pipeline.task(starts_a_mapped_link);
    pipeline.task(keeps_its_number).after(starts_a_mapped_link.map(process_id));
    pipeline.task(takes_fragile).one_at_a_time_per("account");
    pipeline.task(names_a_huge_program);
    pipeline.task(says_too_much);
    pipeline.task(sends_a_broken_message);
    pipeline.task(has_no_deadline).timeout(Duration::MAX).retries(1).finish_by(within_a_week);
}
