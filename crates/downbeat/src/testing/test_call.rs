//! What a task's generated `.test(…)` does around the function, so a test sees what production
//! would: the input and output go through JSON and the stored value limit, and a program task's
//! arguments are checked as the worker checks them.

use std::future::Future;

use crate::task::{
    MAX_VALUE_BYTES, Outcome, Program, ProgramSpec, TaskData, TaskResult, decode, decode_input, encode_output,
    normalize,
};

/// Calls a `#[task]` function with `input` as a run would receive it, and returns how the run
/// would end, with the output as a reader would decode it. A failure once the run was asked to stop
/// (`asked_to_stop` is read after the call) is [`Outcome::Stopped`], as the worker reads it.
///
/// # Panics
///
/// When a start with this input would be refused: it does not encode, does not decode back into
/// its type, or is over the stored value limit.
pub async fn test_call<I: TaskData, O: TaskData, F: Future<Output = TaskResult<O>>>(
    input: &I,
    asked_to_stop: impl Fn() -> bool,
    call: impl FnOnce(I) -> F,
) -> Outcome<O> {
    let input = match as_received(input) {
        Ok(input) => input,
        Err(error) => return Outcome::from(Err(error)),
    };
    match call(input).await {
        Ok(output) => as_read(&output),
        Err(error) if error.may_be_the_stop() && asked_to_stop() => Outcome::Stopped(error.message().to_owned()),
        Err(error) => Outcome::from(Err(error)),
    }
}

/// The program a `#[program]` function names for `input` as a run would receive it, or the
/// failure the worker would end the run with before starting it.
///
/// # Panics
///
/// As [`test_call`] does, when a start with this input would be refused.
pub fn test_program<I: TaskData>(input: &I, program: impl FnOnce(I) -> Program) -> Outcome<ProgramSpec> {
    let input = match as_received(input) {
        Ok(input) => input,
        Err(error) => return Outcome::from(Err(error)),
    };
    let spec = program(input).into_spec();
    match crate::program_runner::refused_argument(&spec) {
        Some(refused) => Outcome::Failed(refused),
        None => Outcome::Succeeded(spec),
    }
}

/// The input as a start stores it and the run's call decodes it.
fn as_received<I: TaskData>(input: &I) -> TaskResult<I> {
    let value =
        serde_json::to_value(input).unwrap_or_else(|error| panic!("the input does not encode as JSON: {error}"));
    let stored =
        normalize::<I>(value, true).unwrap_or_else(|error| panic!("a start with this input would be refused: {error}"));
    decode_input(stored)
}

/// The output as the run stores it and a reader decodes it. A value that does not come back as
/// it went in fails here, though production would store it, because every reader would fail.
fn as_read<O: TaskData>(output: &O) -> Outcome<O> {
    let value = match encode_output(output) {
        Ok(value) => value,
        Err(error) => return Outcome::from(Err(error)),
    };
    let size = value.to_string().len();
    if size > MAX_VALUE_BYTES {
        return Outcome::Failed(format!("the output is {size} bytes; the limit is {} KiB", MAX_VALUE_BYTES / 1024));
    }
    match decode(value) {
        Ok(output) => Outcome::Succeeded(output),
        Err(error) => Outcome::Failed(format!("the output does not decode back into its type: {error}")),
    }
}
