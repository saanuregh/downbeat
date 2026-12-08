//! Tasks: typed async functions, and what the engine keeps about each.
//!
//! A product writes a task as a function with `#[task(…)]` (or `#[program(…)]`). The macro replaces
//! the function with a handle of the same name that implements [`Task`]; everything else refers to
//! the task by that handle. The engine itself works with [`TaskSpec`], the same task with its types
//! erased, so it can store inputs and outputs as JSON and call the function by name in a child
//! process.

mod choices;
mod data;
mod date_kind;
mod dry_run;
mod for_date;
mod limits;
mod outcome;
mod program;
mod queue;
mod run;
mod warnings;

use std::any::TypeId;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

pub use crate::rpc::types::Started;
pub use choices::{Choices, choices};
pub use data::{FieldShape, Shape, TaskData, without_fields};
pub(crate) use data::{ScalarType, decode_strict, identity_hash};
pub use date_kind::{DateKind, Dated, DatedTask, Undated, UndatedTask};
pub use dry_run::DryRun;
#[doc(hidden)]
pub use dry_run::{run_dry_run, test_dry_run};
pub use for_date::ForDate;
#[doc(hidden)]
pub use for_date::{program_date, run_date, test_date};
pub use limits::{Backoff, Limits, OnePerField, RetryOn, RetryOnSet, Turn};
pub(crate) use outcome::TaskEnding;
pub use outcome::{Outcome, TaskError, TaskResult, fail, not_ready, skip};
pub use program::{EXIT_NOT_READY, EXIT_SKIP, Program, ProgramSpec, program_spec};
pub(crate) use program::{ProgramEnv, env_names};
pub use queue::Queue;
pub(crate) use queue::is_queue_name;
pub use run::{MAX_VALUE_BYTES, Run, Start};
pub(crate) use run::{RunLink, RunStartRequest, decode, storable_text, without_nul};
pub(crate) use warnings::Warnings;

use crate::schedule::{DateRule, DatesRule, erase};
use crate::state::LazyState;

/// Every `#[task]` and `#[program]` in the binary registers its name here, so `check` can name a
/// task that no pipeline uses.
#[doc(hidden)]
#[derive(Debug)]
pub struct CompiledTask {
    pub name: &'static str,
}

inventory::collect!(CompiledTask);

/// The names of every task compiled into this binary.
pub(crate) fn compiled_tasks() -> impl Iterator<Item = &'static str> {
    inventory::iter::<CompiledTask>.into_iter().map(|compiled| compiled.name)
}

/// A task: the handle `#[task]` or `#[program]` makes from a function.
pub trait Task: Copy + Send + Sync + 'static {
    /// What the function takes; `()` for a task with no input.
    type Input: TaskData;
    /// What the function returns, and what its children receive.
    type Output: TaskData;
    /// [`Dated`] when the function takes `date: ForDate`, [`Undated`] otherwise.
    type Date: DateKind;
    /// The task's name, stored with every run.
    const NAME: &'static str;
}

/// A task that honours a dry run. `#[task]` and `#[program]` implement it for a task whose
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
    pub(crate) input: Shape,
    pub(crate) output: Shape,
    pub(crate) takes_input: bool,
    /// Its function takes `date: ForDate`: each run is for a date.
    pub(crate) dated: bool,
    /// `latest_date_only`: a run for an older date than the latest is skipped, and it is never
    /// backfilled.
    pub(crate) latest_date_only: bool,
    /// `dates = rule`: which dates the task has, and when each date's runs may start and by when;
    /// every date, at any time, without it.
    pub(crate) dates: Option<DatesRule>,
    /// `accepts = rule`: whether the task accepts a run's input; every input without it.
    pub(crate) accepts: Option<AcceptsRule>,
    /// `if_changed`: a run whose input is the one the task last succeeded on is skipped.
    pub(crate) if_changed: bool,
    /// Its function takes `dry_run: DryRun`: only such a task accepts a dry run.
    pub(crate) supports_dry_run: bool,
    pub(crate) body: Body,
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
    /// The rule function's name, as the attribute writes it.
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

/// How a task's work is done.
pub(crate) enum Body {
    /// A Rust function, called in a child process.
    Function(FunctionBody),
    /// A program the worker starts, described by the program task's function, which the worker calls.
    Program(ProgramFn),
}

/// A program task's function with its types erased: from the input, for a dated one the run's
/// date, and whether the run is dry, the program to start.
pub type ProgramFn = fn(Value, Option<chrono::NaiveDate>, bool) -> std::result::Result<ProgramSpec, String>;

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

/// An input ready to become a run: as its type writes it, the hash of its work, and its `one_per`
/// value.
pub(crate) struct KeyedInput {
    pub(crate) input: Value,
    pub(crate) hash: String,
    pub(crate) turn_value: Option<String>,
}

impl TaskSpec {
    /// Decodes, hashes and reads `one_per` from an input, outside a child process. These call the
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
            Turn::OnePer(field) => Some(field_value_text(&input, field.0)?),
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
    /// A task done by a Rust function. Used by `#[task]`.
    #[doc(hidden)]
    pub fn function<J: Task>(description: Option<&'static str>, limits: Limits, body: FunctionBody) -> Self {
        Self::new::<J>(description, limits, Body::Function(body))
    }

    /// A task done by a program. Used by `#[program]`.
    #[doc(hidden)]
    pub fn program<J: Task>(description: Option<&'static str>, limits: Limits, program: ProgramFn) -> Self {
        Self::new::<J>(description, limits, Body::Program(program))
    }

    fn new<J: Task>(description: Option<&'static str>, limits: Limits, body: Body) -> Self {
        TaskSpec {
            name: J::NAME,
            description,
            limits,
            input: J::Input::shape(),
            output: J::Output::shape(),
            takes_input: TypeId::of::<J::Input>() != TypeId::of::<()>(),
            dated: J::Date::IS_DATED,
            latest_date_only: false,
            dates: None,
            accepts: None,
            if_changed: false,
            supports_dry_run: false,
            body,
            input_ops: InputOps { normalize: normalize::<J::Input>, hash: hash::<J::Input> },
            normalize_output: normalize::<J::Output>,
        }
    }

    /// The same task, `latest_date_only`. Used by `#[task]` and `#[program]` on a dated task.
    #[doc(hidden)]
    #[must_use]
    pub fn latest_date_only(mut self) -> Self {
        self.latest_date_only = true;
        self
    }

    /// The same task with a `dates` rule, the function named `name`. Used by `#[task]` and
    /// `#[program]`.
    #[doc(hidden)]
    #[must_use]
    pub fn with_dates<J: Task, M>(mut self, rule: impl DateRule<J::Input, M>, name: &'static str) -> Self {
        self.dates = Some(erase(rule, name));
        self
    }

    /// The same task with an `accepts` rule, the function named `name`. Used by `#[task]` and
    /// `#[program]`.
    #[doc(hidden)]
    #[must_use]
    pub fn with_accepts<J: Task>(mut self, rule: fn(&J::Input) -> bool, name: &'static str) -> Self {
        self.accepts = Some(accepts_rule::<J::Input, _>(rule, name));
        self
    }

    /// The same task, skipping a run whose input has not changed. Used by `#[task]` and `#[program]`.
    #[doc(hidden)]
    #[must_use]
    pub fn if_changed(mut self) -> Self {
        self.if_changed = true;
        self
    }

    /// The same task, accepting a dry run. Used by `#[task]` and `#[program]` on a function that
    /// takes `dry_run: DryRun`.
    #[doc(hidden)]
    #[must_use]
    pub fn supports_dry_run(mut self) -> Self {
        self.supports_dry_run = true;
        self
    }

    /// Its limits as `check` and the API list them, then "supports dry run" for a task that
    /// accepts one.
    pub(crate) fn describe_limits(&self) -> Vec<String> {
        let mut lines = self.limits.describe();
        if self.supports_dry_run {
            lines.push("supports dry run".to_owned());
        }
        lines
    }

    pub(crate) fn is_program(&self) -> bool {
        matches!(self.body, Body::Program(_))
    }
}

/// Decode a value into `T` and encode it again, so what is stored is what the type would write.
#[allow(clippy::needless_pass_by_value)] // Its type is the `fn(Value, bool)` stored in `InputOps`.
pub(crate) fn normalize<T: TaskData>(value: Value, strict: bool) -> std::result::Result<Value, String> {
    let typed: T = if strict { decode_strict(&value)? } else { decode(value)? };
    let encoded = serde_json::to_value(&typed).map_err(|error| error.to_string())?;
    // Every value the engine stores (input or output) is held to the same limit.
    let size = encoded.to_string().len();
    if size > MAX_VALUE_BYTES {
        return Err(format!("the value is {size} bytes; the limit is {MAX_VALUE_BYTES}"));
    }
    Ok(encoded)
}

fn hash<T: TaskData>(value: &Value) -> std::result::Result<String, String> {
    let typed: T = decode(value.clone())?;
    Ok(identity_hash(&typed.identity()))
}

/// Encode a task's output, for the code `#[task]` generates.
#[doc(hidden)]
pub fn encode_output<T: TaskData>(output: &T) -> TaskResult<Value> {
    serde_json::to_value(output).map_err(|error| TaskError::msg(format!("the output could not be encoded: {error}")))
}

/// Decode a task's input, for the code `#[task]` generates.
#[doc(hidden)]
pub fn decode_input<T: TaskData>(input: Value) -> TaskResult<T> {
    decode(input).map_err(|error| TaskError(TaskEnding::BadInput(format!("the input does not decode: {error}"))))
}

/// Decode a value into its type, with the error as text; used by the code `#[task]` generates.
#[doc(hidden)]
pub fn decode_value<T: TaskData>(value: &Value) -> std::result::Result<T, String> {
    decode(value.clone())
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

    /// `one_per` read the field from the typed input with `serde_json::to_string(&input.field)`
    /// until it moved to the pipeline entry; its text must not change, or a run queued before a
    /// deploy and one after it could execute at once.
    #[test]
    fn one_per_reads_the_same_text_as_the_typed_field_gave() {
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
