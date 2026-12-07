//! Building a run's input and evaluating its conditions, before its first call. This calls the
//! product's code (a link's adapter, the input type and `only_if` tests), so
//! every call is guarded and a panic is kept apart from an error. The worker runs it before a call;
//! a start preview evaluates the same conditions.

use serde_json::Value;

use crate::guard::caught;
use crate::pipeline::Condition;
use crate::registry::RegisteredTask;
use crate::task::KeyedInput;

/// What evaluating a run found.
#[derive(Debug)]
pub(crate) struct Evaluated {
    pub(crate) input: Value,
    pub(crate) input_hash: String,
    /// For `one_per`: the field's value.
    pub(crate) turn_value: Option<String>,
    /// The first `only_if` condition that was false.
    pub(crate) failed_condition: Option<String>,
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
/// order, otherwise the stored input), keys it, and, unless the run ignores conditions, evaluates
/// its `only_if` conditions in order. The first false condition decides
/// (spec 6.3), so nothing after it is called.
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
    let mut prepared = Evaluated { input, input_hash, turn_value, failed_condition: None };
    if ignore_conditions {
        return Ok(prepared);
    }
    for condition in &task.conditions {
        if !holds(task, condition, &prepared.input)? {
            prepared.failed_condition = Some(condition.name.clone());
            break;
        }
    }
    Ok(prepared)
}

/// Whether one `only_if` condition holds for this input.
pub(crate) fn holds(task: &RegisteredTask, condition: &Condition, input: &Value) -> Result<bool, NotEvaluated> {
    let what = format!("the condition '{}' of {}", condition.name, task.spec.name);
    caught_as_not_evaluated(&what, || (condition.test)(input))?.map_err(NotEvaluated::BadInput)
}

fn caught_as_not_evaluated<T>(what: &str, call: impl FnOnce() -> T) -> Result<T, NotEvaluated> {
    caught(what, call).map_err(NotEvaluated::Panic)
}
