//! What a task's generated `.test(…)` does around the function, so a test sees what production
//! would: the input and output go through JSON and the stored value limit.

use std::future::Future;

use crate::task::{
    Outcome, Task, TaskData, TaskResult, decode, decode_input, encode_output, normalize, refuse_unstorable,
};

/// Calls the function of the `#[task]` `J` with `input` as a run would receive it, and returns how
/// the run would end, with the output as a reader would decode it. A failure once the run was asked to stop
/// (`asked_to_stop` is read after the call) is [`Outcome::Stopped`], as the worker reads it.
///
/// # Panics
///
/// When a start with this input would be refused: it does not encode, does not decode back into
/// its type, or is over the stored value limit.
pub async fn test_call<J: Task, F: Future<Output = TaskResult<J::Output>>>(
    input: &J::Input,
    asked_to_stop: impl Fn() -> bool,
    call: impl FnOnce(J::Input) -> F,
) -> Outcome<J::Output> {
    let input = match as_received(input) {
        Ok(input) => input,
        Err(error) => return Outcome::from(Err(error)),
    };
    match call(input).await {
        Ok(output) => as_read::<J>(&output),
        Err(error) if error.may_be_the_stop() && asked_to_stop() => Outcome::Stopped(error.message().to_owned()),
        Err(error) => Outcome::from(Err(error)),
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
fn as_read<J: Task>(output: &J::Output) -> Outcome<J::Output> {
    let value = match encode_output::<J>(output) {
        Ok(value) => value,
        Err(error) => return Outcome::from(Err(error)),
    };
    if let Err(error) = refuse_unstorable(&value, "output") {
        return Outcome::Failed(error);
    }
    match decode(value) {
        Ok(output) => Outcome::Succeeded(output),
        Err(error) => Outcome::Failed(format!("the output does not decode back into its type: {error}")),
    }
}
