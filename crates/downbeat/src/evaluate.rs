//! Building a run's input and testing it with the task's `accepts` rule, before its first call.
//! This calls the product's code (a link's `.when` rule and adapter, the input type and the
//! `accepts` rule), so every call is guarded and a panic is kept apart from an error. The worker
//! runs it before a call; a start preview tests the same rule.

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
    /// What the task's `accepts` rule found against the input, if anything. It is acted on only
    /// after the task's `dates` rule, because a date off decides first (spec 6.3).
    pub(crate) not_accepted: Option<NotAccepted>,
}

/// Why the task's `accepts` rule did not accept a run's input.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NotAccepted {
    /// The rule, by this name, returned false.
    By(&'static str),
    /// The rule could not test the input: it panicked, or the input did not fit.
    Failed(NotEvaluated),
}

/// Why a run could not be evaluated.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NotEvaluated {
    /// The input, or what the parents handed over, does not fit: an error the product's code gave.
    BadInput(String),
    /// The product's code panicked.
    Panic(String),
    /// The `.when` rule of the link that created the run, after these parents, was false.
    LinkNotTaken { after: Vec<&'static str>, rule: String },
}

/// What a linked run's parents handed over: their tasks and outputs, in the link's order.
#[derive(Debug)]
pub(crate) struct HandedOver {
    pub(crate) tasks: Vec<String>,
    pub(crate) outputs: Vec<Value>,
}

/// Builds the run's input (for a linked run from what each parent handed over, in the link's
/// order, once the link's `.when` rule holds; otherwise the stored input), keys it, and, unless
/// the run ignores conditions, tests it with the task's `accepts` rule (spec 6.3). A run that
/// ignores conditions does not call the link's `.when` rule either.
pub(crate) fn evaluate(
    task: &RegisteredTask,
    input: Option<Value>,
    parents: Option<HandedOver>,
    ignore_conditions: bool,
) -> Result<Evaluated, NotEvaluated> {
    let name = task.spec.name;
    let input = match parents {
        Some(HandedOver { tasks, outputs }) => {
            let link = task.link_after(&tasks).ok_or_else(|| {
                NotEvaluated::BadInput(format!("no link of {name} follows {} any more", tasks.join(" and ")))
            })?;
            if !ignore_conditions && let Some(when) = &link.when {
                let what = format!("the condition '{}' of the link to {name}", when.name);
                let taken = caught_as_not_evaluated(&what, || (when.test)(&outputs))?.map_err(link_data_unfit)?;
                if !taken {
                    return Err(NotEvaluated::LinkNotTaken { after: link.parents.clone(), rule: when.name.to_owned() });
                }
            }
            caught_as_not_evaluated(&format!("the link to {name}"), || (link.adapt)(outputs))?
                .map_err(link_data_unfit)?
        }
        None => input.unwrap_or(Value::Null),
    };
    let KeyedInput { input, hash: input_hash, turn_value } =
        caught_as_not_evaluated(&format!("the input type of {name}"), || task.spec.input_ops.key(input, false))?
            .map_err(NotEvaluated::BadInput)?;
    let mut prepared = Evaluated { input, input_hash, turn_value, not_accepted: None };
    if ignore_conditions {
        return Ok(prepared);
    }
    prepared.not_accepted = match accepts(task, &prepared.input) {
        Ok(true) => None,
        Ok(false) => task.spec.accepts.as_ref().map(|rule| NotAccepted::By(rule.name)),
        Err(error) => Some(NotAccepted::Failed(error)),
    };
    Ok(prepared)
}

/// Whether the task's `accepts` rule accepts this input; every input without one.
pub(crate) fn accepts(task: &RegisteredTask, input: &Value) -> Result<bool, NotEvaluated> {
    let Some(rule) = &task.spec.accepts else { return Ok(true) };
    let what = format!("the condition '{}' of {}", rule.name, task.spec.name);
    caught_as_not_evaluated(&what, || (rule.test)(input))?.map_err(NotEvaluated::BadInput)
}

fn link_data_unfit(error: impl std::fmt::Display) -> NotEvaluated {
    NotEvaluated::BadInput(format!("the link's data does not fit: {error}"))
}

fn caught_as_not_evaluated<T>(what: &str, call: impl FnOnce() -> T) -> Result<T, NotEvaluated> {
    caught(what, call).map_err(NotEvaluated::Panic)
}
