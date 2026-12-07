//! Tasks for tests of child processes, program tasks and stopping.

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

/// Writes the id of the process its function runs in to the file its input names, then takes five
/// seconds to name its program, past its one-second timeout.
#[program(timeout = 1.seconds())]
pub fn names_its_program_slowly(input: Text) -> Program {
    let _ = std::fs::write(&input.text, std::process::id().to_string());
    std::thread::sleep(Duration::from_secs(5));
    Program::new("/bin/true")
}

/// Returns its input's text as a `Touchy`, or fails for `fail`, so a test can mark the failed run
/// as succeeded with an output that panics when it is decoded.
#[task]
pub async fn touchy_output(_run: Run, input: Text) -> TaskResult<Touchy> {
    if input.text == "fail" {
        return Err(TaskError::msg("told to fail"));
    }
    Ok(Touchy { text: input.text })
}

/// Its condition panics for the text `panic`.
#[task(accepts = calm)]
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

#[task]
pub async fn keeps_its_number(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Starts a helper that ignores SIGTERM, writes `<helper pid> <own pid> <own process group>` to
/// the file its input names, then runs past its one-second timeout. Only killing the child's
/// process group ends the helper.
#[task(timeout = 1.seconds())]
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
#[program]
pub fn leaves_a_helper(input: Text) -> Program {
    shell(r#"sleep 300 & echo $! > "$PID_FILE""#).env("PID_FILE", input.text)
}

/// Writes 40 000 bytes of `a`, then a line `the end`, to standard error, and exits 1.
#[program]
pub fn long_stderr() -> Program {
    shell("head -c 40000 /dev/zero | tr '\\0' a >&2; echo >&2; echo 'the end' >&2; exit 1")
}

/// Prints its secret and the definition's secret to standard error, the first so that the
/// 16 KiB cut falls inside it, and fails.
#[program]
pub fn tells_secrets() -> Program {
    shell(
        "echo \"the definition's secret is $E2E_DEFINITION_SECRET\" >&2; echo \"$E2E_SECRET\" >&2; \
         head -c 16372 /dev/zero | tr '\\0' b >&2; echo >&2; exit 1",
    )
    .pass_secret_env(["E2E_SECRET"])
}

/// Prints the value of `E2E_SECRET`, which it passes as a secret, to standard output and standard
/// error, and succeeds.
#[program]
pub fn prints_secrets() -> Program {
    shell("echo \"program stdout has $E2E_SECRET\"; echo \"program stderr has $E2E_SECRET\" >&2")
        .pass_secret_env(["E2E_SECRET"])
}

/// Times out after a second, then takes two seconds to clean up, writing the file it is given: its
/// own grace of three seconds lets it finish, where the definition's one second would not.
#[task(timeout = 1.seconds(), kill_grace = 3.seconds())]
pub async fn cleans_up_slowly(run: Run, input: Text) -> TaskResult<()> {
    run.cancelled().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    std::fs::write(&input.text, "cleaned up").map_err(|error| TaskError::msg(error.to_string()))?;
    Ok(())
}

/// The same as `cleans_up_slowly`, for a program task's program. Its grace is longer than the test
/// product's `stop_within`, so `check` warns about it.
#[program(timeout = 1.seconds(), kill_grace = 8.seconds())]
pub fn program_cleans_up_slowly(input: Text) -> Program {
    shell("trap 'sleep 2; echo cleaned up > \"$CLEANUP_FILE\"; exit 0' TERM; sleep 60 & wait")
        .env("CLEANUP_FILE", input.text)
}

/// Times out after a second, then takes eight seconds to clean up, writing the file it is given. Its
/// grace of twenty seconds is far past the test product's lease, so only a lease lost during the
/// grace can cut the cleanup short.
#[task(timeout = 1.seconds(), kill_grace = 20.seconds())]
pub async fn cleans_up_for_long(run: Run, input: Text) -> TaskResult<()> {
    run.cancelled().await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    std::fs::write(&input.text, "cleaned up").map_err(|error| TaskError::msg(error.to_string()))?;
    Ok(())
}

/// The same as `cleans_up_for_long`, for a program task's program.
#[program(timeout = 1.seconds(), kill_grace = 20.seconds())]
pub fn program_cleans_up_for_long(input: Text) -> Program {
    shell("trap 'sleep 8; echo cleaned up > \"$CLEANUP_FILE\"; exit 0' TERM; sleep 60 & wait")
        .env("CLEANUP_FILE", input.text)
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
#[program]
pub fn tells_shared() -> Program {
    shell(r#"[ "$E2E_SHARED" = shared ] || { echo "E2E_SHARED is '$E2E_SHARED'" >&2; exit 1; }"#)
}

/// Says it is not ready (exit 75) as soon as it is asked to stop.
#[program]
pub fn not_ready_when_asked_to_stop() -> Program {
    shell("trap 'exit 75' TERM; sleep 60 & wait")
}

/// A program that sleeps for a minute as the group leader itself.
#[program]
pub fn sleeps_a_minute() -> Program {
    shell("exec sleep 60")
}

/// An input that panics at one stage of being started, by its `stage`: `decode` when it is
/// decoded, `identity` when it is hashed, `one_per` when its `one_per` field is read. Any other
/// stage is harmless.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fragile {
    #[serde(deserialize_with = "fragile_stage")]
    pub stage: String,
    /// Written as plain text with the whole input; only its own `Serialize`, which `one_per`
    /// uses alone, panics.
    #[serde(serialize_with = "plain_account")]
    pub account: Account,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Account(pub String);

impl Serialize for Account {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        assert!(self.0 != "one_per", "this one_per field panics on purpose");
        serializer.serialize_str(&self.0)
    }
}

fn plain_account<S: serde::Serializer>(account: &Account, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&account.0)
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
        downbeat::Shape { type_name: "Fragile".into(), fields: Vec::new() }
    }
}

/// One per account, so starting it reads its input's `one_per` field.
#[task(one_per = account)]
pub async fn takes_fragile(_run: Run, input: Fragile) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

/// More than the four MiB a message from the child may hold.
const OVER_A_MESSAGE: usize = 5 * 1024 * 1024;

/// Names a program with an argument far longer than Linux accepts, so it cannot be started.
#[program]
pub fn names_a_huge_program() -> Program {
    Program::new("/bin/sh").arg("x".repeat(OVER_A_MESSAGE))
}

/// Reports a progress line too large for one message, then fails with an error as large for the
/// text `fail`, or succeeds.
#[task]
pub async fn says_too_much(run: Run, input: Text) -> TaskResult<()> {
    run.progress("p".repeat(OVER_A_MESSAGE));
    if input.text == "fail" {
        return Err(TaskError::msg("e".repeat(OVER_A_MESSAGE)));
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

pub(crate) fn process_rules_tasks(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(tells_its_runtime);
    pipeline.task(names_its_downbeat_variables);
    pipeline.task(names_its_program_slowly);
    pipeline.task(touchy_output);
    pipeline.task(panics_when_tested);
    pipeline.task(leaves_a_helper);
    pipeline.task(long_stderr);
    pipeline.task(tells_secrets);
    pipeline.task(prints_secrets);
    pipeline.task(tells_shared);
    pipeline.task(cleans_up_slowly);
    pipeline.task(program_cleans_up_slowly);
    pipeline.task(cleans_up_for_long);
    pipeline.task(program_cleans_up_for_long);
    pipeline.task(ticks_and_checkpoints);
    pipeline.task(not_ready_when_asked_to_stop);
    pipeline.task(sleeps_a_minute);
    pipeline.task(function_times_out_with_a_helper);
    pipeline.task(starts_a_mapped_link);
    pipeline
        .task(keeps_its_number)
        .after(starts_a_mapped_link.map(|_: Number| Number { n: i64::from(std::process::id()) }));
    pipeline.task(takes_fragile);
    pipeline.task(names_a_huge_program);
    pipeline.task(says_too_much);
}
