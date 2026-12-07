//! Building a run's input and testing it with the task's `accepts` rule, before its first call.
//! This calls the product's code (a link's adapter, the input type and the `accepts` rule), so
//! every call is guarded and a panic is kept apart from an error. The worker runs it before a call;
//! a start preview tests the same rule.

use serde_json::Value;

use crate::guard::caught;
use crate::registry::RegisteredTask;
use crate::task::KeyedInput;

/// What evaluating a run found.
#[derive(Debug)]
pub(crate) struct Evaluated {
    pub(crate) input: Value,
    pub(crate) input_hash: String,
    /// For `one_per`: the field's value.
    pub(crate) turn_value: Option<String>,
    /// The name of the task's `accepts` rule, when it does not accept the input.
    pub(crate) not_accepted_by: Option<&'static str>,
}

/// Why a run could not be evaluated.
#[derive(Debug, PartialEq)]
pub(crate) enum NotEvaluated {
    /// The input, or what the parents handed over, does not fit: an error the product's code gave.
    BadInput(String),
    /// The product's code panicked.
    Panic(String),
}

/// Builds the run's input (for a linked run from what each parent handed over, in the link's
/// order, otherwise the stored input), keys it, and, unless the run ignores conditions, tests it
/// with the task's `accepts` rule (spec 6.3).
pub(crate) fn evaluate(
    task: &RegisteredTask,
    input: Option<Value>,
    parents: Option<Vec<Value>>,
    ignore_conditions: bool,
) -> Result<Evaluated, NotEvaluated> {
    let name = task.spec.name;
    let input = match (parents, &task.link) {
        (Some(handed_over), Some(link)) => {
            caught_as_not_evaluated(&format!("the link to {name}"), || (link.adapt)(handed_over))?
                .map_err(|error| NotEvaluated::BadInput(format!("the link's data does not fit: {error}")))?
        }
        _ => input.unwrap_or(Value::Null),
    };
    let KeyedInput { input, hash: input_hash, turn_value } =
        caught_as_not_evaluated(&format!("the input type of {name}"), || task.spec.input_ops.key(input, false))?
            .map_err(NotEvaluated::BadInput)?;
    let mut prepared = Evaluated { input, input_hash, turn_value, not_accepted_by: None };
    if ignore_conditions {
        return Ok(prepared);
    }
    if !accepts(task, &prepared.input)? {
        prepared.not_accepted_by = task.spec.accepts.as_ref().map(|rule| rule.name);
    }
    Ok(prepared)
}

/// Whether the task's `accepts` rule accepts this input; every input without one.
pub(crate) fn accepts(task: &RegisteredTask, input: &Value) -> Result<bool, NotEvaluated> {
    let Some(rule) = &task.spec.accepts else { return Ok(true) };
    let what = format!("the condition '{}' of {}", rule.name, task.spec.name);
    caught_as_not_evaluated(&what, || (rule.test)(input))?.map_err(NotEvaluated::BadInput)
}

fn caught_as_not_evaluated<T>(what: &str, call: impl FnOnce() -> T) -> Result<T, NotEvaluated> {
    caught(what, call).map_err(NotEvaluated::Panic)
}
