//! Tasks: typed async functions, and what the engine keeps about each.
//!
//! A product writes a task as a function with `#[task]`. The macro replaces
//! the function with a handle of the same name that implements [`Task`]; everything else refers to
//! the task by that handle. The engine itself works with [`TaskSpec`], the same task with its types
//! erased, so it can store inputs and outputs as JSON and call the function by name in a child
//! process.

mod choices;
mod data;
mod dry_run;
mod field_kind;
mod for_date;
mod limits;
mod outcome;
mod program;
mod queue;
mod run;
mod shape;
mod warnings;

use std::any::TypeId;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use crate::rpc::types::Started;
pub use data::{
    DerivedOutput, FieldIdentity, Json, NestedIdentity, OutputType, PlainIdentity, SerdeOutput, TaskData,
    compared_identity, whole_identity, whole_shape,
};
pub(crate) use data::{decode_strict, identity_hash};
pub use dry_run::DryRun;
#[doc(hidden)]
pub use dry_run::{run_dry_run, test_dry_run};
pub use field_kind::{
    FieldKind, FieldMeta, FieldProbe, FieldType, KnownFieldProbe, MAX_FIELD_KIND_DEPTH, SerdeFieldProbe,
    WrappedFieldProbe, push_unit_variant,
};
pub use for_date::ForDate;
#[doc(hidden)]
pub use for_date::{run_date, test_date};
pub use limits::{Backoff, Failure, Limits};
pub(crate) use limits::{FailureSet, OneAtATimePerField, Turn};
pub(crate) use outcome::TaskEnding;
pub use outcome::{Outcome, TaskError, TaskResult, fail, fail_without_retry, not_ready, skip};
pub use program::{EXIT_NOT_READY, EXIT_SKIP, Program, ProgramSpec};
pub(crate) use program::{ProgramEnv, env_names};
pub use queue::Queue;
pub(crate) use queue::is_name;
pub use run::{MAX_VALUE_BYTES, Run};
pub(crate) use run::{RunLink, decode, holds_nul, refuse_unstorable, storable_text, without_nul};
pub use shape::{FieldShape, Shape};
pub(crate) use warnings::Warnings;

use crate::schedule::{DatesRule, TimeFn};
use crate::state::LazyState;

/// A task: the handle `#[task]` makes from a function. Implement it with `#[task]`; a hand-written
/// impl shows its output as JSON and compares it whole.
pub trait Task: Copy + Send + Sync + 'static {
    /// What the function takes; `()` for a task with no input. A person can type it into the
    /// console, so it has a shape.
    type Input: TaskData;
    /// What the function returns, and what its children receive: any serde type. One that
    /// implements [`TaskData`] gets form fields in the console, and `.when_changed()` leaves out
    /// its `not_compared` fields; any other is edited as JSON and compared whole.
    type Output: Serialize + DeserializeOwned + Send + Sync + 'static;
    /// The task's name, stored with every run.
    const NAME: &'static str;

    /// The output's shape. `#[task]` writes it; do not write it by hand.
    #[doc(hidden)]
    fn output_shape() -> Shape {
        whole_shape::<Self>()
    }

    /// The part of an output `.when_changed()` compares. `#[task]` writes it; do not write it by
    /// hand.
    #[doc(hidden)]
    fn output_identity(output: &Self::Output) -> Value {
        whole_identity::<Self>(output)
    }
}

/// A task that honours a dry run. `#[task]` implements it for a task whose
/// function takes `dry_run: DryRun`; a typed start's `.dry_run()` and `TestRun::dry_run` ask for it.
#[diagnostic::on_unimplemented(
    message = "the task `{Self}` does not support dry runs",
    label = "this needs a task whose function takes `dry_run: DryRun`",
    note = "give the function a `dry_run: DryRun` parameter once it honours it, or start it without `.dry_run()`"
)]
pub trait SupportsDryRun: Task {}

/// A task that runs in a definition whose state is `S`: `#[task]` implements it for every `S` when
/// the function takes no state, and for `S` alone when it takes `state: &S`. A pipeline of a
/// `Definition<S>` names only tasks that implement it, so a task taking another state does not
/// compile there.
#[diagnostic::on_unimplemented(
    message = "the task `{Self}` does not take the definition's state `{S}`",
    label = "this task takes another state",
    note = "a task in a `Definition<{S}>` takes `&{S}` or no state; give the task `&{S}`, or name it in a definition whose state it takes",
    note = "if the type it takes by reference is its input, take the input by value instead"
)]
pub trait RunsWith<S>: Task {
    /// The task with its types erased, for the engine, its body reading this state.
    #[doc(hidden)]
    fn spec(state: &Arc<LazyState<S>>) -> TaskSpec;
}

/// What the engine keeps about a task.
#[expect(clippy::struct_excessive_bools, reason = "independent facts of the task")]
pub struct TaskSpec {
    pub(crate) name: &'static str,
    /// The task function's doc comment.
    pub(crate) description: Option<&'static str>,
    pub(crate) limits: Limits,
    input: LazyShape,
    output: LazyShape,
    pub(crate) takes_input: bool,
    /// Its function takes `date: ForDate`: it reads the date its run is for. Every run has a date
    /// either way; this is only shown.
    pub(crate) reads_date: bool,
    /// `latest_date_only`: a run for an older date than the latest is skipped, and it is never
    /// backfilled.
    pub(crate) latest_date_only: bool,
    /// `.dates(rule)`: which dates the task has; every date without it.
    pub(crate) dates: Option<DatesRule>,
    /// `.not_before(function)`: a run for a date waits until the time it gives; no wait without it.
    pub(crate) not_before: Option<TimeFn>,
    /// `.start_by(function)`: no try of a run for a date starts after the time it gives.
    pub(crate) start_by: Option<TimeFn>,
    /// `.finish_by(function)`: a try of a run for a date starts only while its timeout and time to
    /// stop still fit before the time it gives.
    pub(crate) finish_by: Option<TimeFn>,
    /// `.ready_by(function)`: a not-ready call that began at or after the time it gives for a run's
    /// date fails the run instead of waiting.
    pub(crate) ready_by: Option<TimeFn>,
    /// `accepts = rule`: whether the task accepts a run's input; every input without it.
    pub(crate) accepts: Option<AcceptsRule>,
    /// Its function takes `dry_run: DryRun`: only such a task accepts a dry run.
    pub(crate) supports_dry_run: bool,
    /// `.off_if(condition, reason)`: the task is off in this deployment, for this reason; every start is refused.
    pub(crate) off: Option<String>,
    /// The task's function, called in a child process.
    pub(crate) body: FunctionBody,
    pub(crate) input_ops: InputOps,
    /// Decode and re-encode an output: for a person recording one by hand.
    pub(crate) normalize_output: fn(Value, bool) -> std::result::Result<Value, String>,
}

impl std::fmt::Debug for TaskSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskSpec").field("name", &self.name).field("limit", &self.limits).finish_non_exhaustive()
    }
}

/// A task's `accepts` rule with its types erased: whether the task accepts an input, or why the
/// input could not be read.
#[derive(Clone)]
pub(crate) struct AcceptsRule {
    /// The rule function's name.
    pub(crate) name: &'static str,
    pub(crate) test: AcceptsTest,
}

/// An `accepts` rule with its types erased, named `name`.
pub(crate) fn accepts_rule<I: TaskData, R>(rule: R, name: &'static str) -> AcceptsRule
where
    R: Fn(&I) -> bool + Send + Sync + 'static,
{
    let test = Arc::new(move |input: &Value| decode::<I>(input.clone()).map(|input| rule(&input)));
    AcceptsRule { name, test }
}

/// Whether an input is accepted, or why it could not be read.
pub(crate) type AcceptsTest = Arc<dyn Fn(&Value) -> std::result::Result<bool, String> + Send + Sync>;

/// A task function with its types erased: decode the input, build or read the state it takes, call
/// it, encode the output.
pub type FunctionBody = Arc<dyn Fn(Run, Value) -> BoxFuture<'static, TaskResult<Value>> + Send + Sync>;

/// Operations on a task's input that need its type.
pub(crate) struct InputOps {
    /// Decode and re-encode an input; strictly (no unknown fields) for one sent by a caller.
    pub(crate) normalize: fn(Value, bool) -> std::result::Result<Value, String>,
    /// The hash that identifies an input's work.
    pub(crate) hash: fn(&Value) -> std::result::Result<String, String>,
}

/// An input ready to become a run: as its type writes it, the hash of its work, and its `one_at_a_time_per`
/// value.
#[derive(Debug, Clone)]
pub(crate) struct KeyedInput {
    pub(crate) input: Value,
    pub(crate) hash: String,
    pub(crate) turn_value: Option<String>,
}

struct LazyShape {
    build: fn() -> Shape,
    cache: std::sync::OnceLock<Shape>,
}

impl LazyShape {
    fn new(build: fn() -> Shape) -> Self {
        Self { build, cache: std::sync::OnceLock::new() }
    }

    fn get(&self) -> &Shape {
        self.cache.get_or_init(self.build)
    }
}

impl TaskSpec {
    /// The task's input shape, computed on first read so workers and child processes do not probe
    /// enum choices on startup.
    pub(crate) fn input_shape(&self) -> &Shape {
        self.input.get()
    }

    /// The task's output shape, computed on first read.
    pub(crate) fn output_shape(&self) -> &Shape {
        self.output.get()
    }

    /// Decodes, hashes and reads `one_at_a_time_per` from an input, outside a child process. These call the
    /// product's types, so a panic is caught and becomes an error that names the task.
    pub(crate) fn keyed(&self, value: Value, strict: bool) -> std::result::Result<KeyedInput, String> {
        crate::guard::guarded(&format!("the input type of {}", self.name), || self.key(value, strict))
    }

    /// [`TaskSpec::keyed`] without the guard, for a caller that guards it and tells a panic apart.
    pub(crate) fn key(&self, value: Value, strict: bool) -> std::result::Result<KeyedInput, String> {
        let input = (self.input_ops.normalize)(value, strict)?;
        let hash = (self.input_ops.hash)(&input)?;
        let turn_value = match self.limits.turn {
            Turn::SameWork => None,
            Turn::OneAtATimePer(field) => Some(field_value_text(&input, field.0)?),
        };
        Ok(KeyedInput { input, hash, turn_value })
    }
}

/// The value of one field of an input as its type writes it, as JSON text: `null` for a field the
/// type leaves out, as it writes a `None` it skips.
fn field_value_text(input: &Value, field: &str) -> std::result::Result<String, String> {
    serde_json::to_string(input.get(field).unwrap_or(&Value::Null)).map_err(|error| error.to_string())
}

impl TaskSpec {
    /// The task as its function makes it, with the default limits and rules; its pipeline entry
    /// sets the rest. Used by `#[task]`.
    #[doc(hidden)]
    pub fn function<J: Task>(description: Option<&'static str>, body: FunctionBody) -> Self {
        TaskSpec {
            name: J::NAME,
            description,
            limits: Limits::DEFAULT,
            input: LazyShape::new(J::Input::shape),
            output: LazyShape::new(J::output_shape),
            takes_input: TypeId::of::<J::Input>() != TypeId::of::<()>(),
            reads_date: false,
            latest_date_only: false,
            dates: None,
            not_before: None,
            start_by: None,
            finish_by: None,
            ready_by: None,
            accepts: None,
            supports_dry_run: false,
            off: None,
            body,
            input_ops: InputOps { normalize: normalize::<J::Input>, hash: hash::<J::Input> },
            normalize_output: normalize::<J::Output>,
        }
    }

    /// The same task, accepting a dry run. Used by `#[task]` on a function that
    /// takes `dry_run: DryRun`.
    #[doc(hidden)]
    #[must_use]
    pub fn supports_dry_run(mut self) -> Self {
        self.supports_dry_run = true;
        self
    }

    /// The same task, marked as reading its run's date. Used by `#[task]` on a
    /// function that takes `date: ForDate`.
    #[doc(hidden)]
    #[must_use]
    pub fn reads_date(mut self) -> Self {
        self.reads_date = true;
        self
    }

    /// Its limits as `check` and the API list them: the longest a run can work, the limits that
    /// differ from the defaults, then "supports dry run" for a task that accepts one.
    pub(crate) fn describe_limits(&self) -> Vec<String> {
        let mut lines = vec![self.limits.longest_run()];
        lines.extend(self.limits.describe());
        if self.supports_dry_run {
            lines.push("supports dry run".to_owned());
        }
        lines
    }
}

/// Decode a value into `T` and encode it again, so what is stored is what the type would write.
#[allow(clippy::needless_pass_by_value)] // Its type is the `fn(Value, bool)` stored in `InputOps`.
pub(crate) fn normalize<T: Serialize + DeserializeOwned>(
    value: Value,
    strict: bool,
) -> std::result::Result<Value, String> {
    let typed: T = if strict { decode_strict(&value)? } else { decode(value)? };
    let encoded = serde_json::to_value(&typed).map_err(|error| error.to_string())?;
    refuse_unstorable(&encoded, "value")?;
    Ok(encoded)
}

/// The hash that identifies a value of `T`: of its fields, without those marked
/// `#[task_data(not_compared)]`. An input's hash; `.when_changed()` hashes the same way.
pub(crate) fn hash<T: TaskData>(value: &Value) -> std::result::Result<String, String> {
    let typed: T = decode(value.clone())?;
    Ok(identity_hash(&typed.identity()))
}

/// Encode `J`'s output, for the code `#[task]` generates. Keyed by the task, so an output that is
/// not serde fails once, at its `impl Task`.
#[doc(hidden)]
pub fn encode_output<J: Task>(output: &J::Output) -> TaskResult<Value> {
    serde_json::to_value(output).map_err(|error| TaskError::from(format!("the output could not be encoded: {error}")))
}

/// Decode a task's input, for the code `#[task]` generates.
#[doc(hidden)]
pub fn decode_input<T: TaskData>(input: Value) -> TaskResult<T> {
    decode(input).map_err(|error| TaskError(TaskEnding::BadInput(format!("the input does not decode: {error}"))))
}

#[cfg(test)]
mod tests {
    use serde::Serialize;

    #[derive(Serialize)]
    enum Region {
        North,
    }

    #[derive(Serialize)]
    struct Order {
        account: String,
        amount: u32,
        live: bool,
        region: Region,
        note: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tag: Option<u8>,
    }

    /// `one_at_a_time_per` read the field from the typed input with `serde_json::to_string(&input.field)`
    /// until it moved to the pipeline entry; its text must not change, or a run queued before a
    /// deploy and one after it could execute at once.
    #[test]
    fn one_at_a_time_per_reads_the_same_text_as_the_typed_field_gave() {
        let order =
            Order { account: "acme".into(), amount: 7, live: true, region: Region::North, note: None, tag: None };
        let input = serde_json::to_value(&order).unwrap();
        let read = |field| super::field_value_text(&input, field).unwrap();
        let before = |value: Result<String, serde_json::Error>| value.unwrap();
        assert_eq!(read("account"), before(serde_json::to_string(&order.account)));
        assert_eq!(read("amount"), before(serde_json::to_string(&order.amount)));
        assert_eq!(read("live"), before(serde_json::to_string(&order.live)));
        assert_eq!(read("region"), before(serde_json::to_string(&order.region)));
        assert_eq!(read("note"), before(serde_json::to_string(&order.note)));
        assert_eq!(read("tag"), before(serde_json::to_string(&order.tag)), "a skipped None reads as null");
    }
}
