//! Building a run's input and evaluating its conditions, before its first call. This calls the
//! product's code (a link's adapter, the input type, `only_if` tests and `done_for` closures), so
//! every call is guarded and a panic is kept apart from an error. The worker runs it before a call;
//! a start preview evaluates the same conditions.

use serde_json::Value;

use crate::guard::caught;
use crate::job::KeyedInput;
use crate::pipeline::{Condition, NeedSpec, NeedTest};
use crate::registry::RegisteredJob;

/// What evaluating a run found.
#[derive(Debug)]
pub(crate) struct Evaluated {
    pub(crate) input: Value,
    pub(crate) input_hash: String,
    /// For `one_per`: the field's value.
    pub(crate) turn_value: Option<String>,
    /// The first `only_if` condition that was false.
    pub(crate) failed_condition: Option<String>,
    /// For each need, in order: the hash of the input the needed job must have succeeded for, or
    /// nothing for a `done_within` or `done_on_same_date` need.
    pub(crate) need_hashes: Vec<Option<String>>,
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
/// its `only_if` conditions in order and its needs' hashes. The first false condition decides
/// (spec 6.3), so nothing after it is called.
pub(crate) fn evaluate(
    job: &RegisteredJob,
    input: Option<Value>,
    parents: Option<Vec<Value>>,
    ignore_conditions: bool,
) -> Result<Evaluated, NotEvaluated> {
    let name = job.spec.name;
    let input = match (parents, &job.link) {
        (Some(handed_over), Some(link)) => {
            caught_as_not_evaluated(&format!("the link to {name}"), || (link.adapt)(handed_over))?
                .map_err(|error| NotEvaluated::BadInput(format!("the link's data does not fit: {error}")))?
        }
        _ => input.unwrap_or(Value::Null),
    };
    let KeyedInput { input, hash: input_hash, turn_value } =
        caught_as_not_evaluated(&format!("the input type of {name}"), || job.spec.input_ops.key(input, false))?
            .map_err(NotEvaluated::BadInput)?;
    let mut prepared = Evaluated { input, input_hash, turn_value, failed_condition: None, need_hashes: Vec::new() };
    if ignore_conditions {
        return Ok(prepared);
    }
    for condition in &job.conditions {
        if !holds(job, condition, &prepared.input)? {
            prepared.failed_condition = Some(condition.name.clone());
            return Ok(prepared);
        }
    }
    prepared.need_hashes = job.needs.iter().map(|need| need_hash(need, &prepared.input)).collect::<Result<_, _>>()?;
    Ok(prepared)
}

/// Whether one `only_if` condition holds for this input.
pub(crate) fn holds(job: &RegisteredJob, condition: &Condition, input: &Value) -> Result<bool, NotEvaluated> {
    let what = format!("the condition '{}' of {}", condition.name, job.spec.name);
    caught_as_not_evaluated(&what, || (condition.test)(input))?.map_err(NotEvaluated::BadInput)
}

/// For a `done_for` need, the hash of the input the needed job must have succeeded for; nothing
/// for a `done_within` or `done_on_same_date` need.
pub(crate) fn need_hash(need: &NeedSpec, input: &Value) -> Result<Option<String>, NotEvaluated> {
    match &need.test {
        NeedTest::DoneFor(hash_of) => {
            let what = format!("the input a need on {} looks for", need.job);
            caught_as_not_evaluated(&what, || hash_of(input))?.map(Some).map_err(NotEvaluated::BadInput)
        }
        NeedTest::DoneWithin(_) | NeedTest::DoneOnSameDate => Ok(None),
    }
}

fn caught_as_not_evaluated<T>(what: &str, call: impl FnOnce() -> T) -> Result<T, NotEvaluated> {
    caught(what, call).map_err(NotEvaluated::Panic)
}
