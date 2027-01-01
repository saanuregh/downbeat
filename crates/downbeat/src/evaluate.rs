//! Building a run's input and testing it with the task's `accepts` rule, before its first call.
//! This calls the product's code (a link's `.when` rule and adapter, the parents' output types for
//! `.when_changed()`, the input type and the `accepts` rule), so every call is guarded and a panic
//! is kept apart from an error. It reads no database: the worker runs it before a call, and a start
//! preview tests the same rule.

use serde_json::Value;

use crate::guard::caught;
use crate::pipeline::HandedOverKey;
use crate::registry::RegisteredTask;
use crate::task::KeyedInput;

/// What evaluating a run found.
#[derive(Debug)]
pub(crate) struct Evaluated {
    pub(crate) input: Value,
    pub(crate) input_hash: String,
    /// For `one_at_a_time_per`: the field's value.
    pub(crate) turn_value: Option<String>,
    /// What the task's `accepts` rule found against the input, if anything. It is acted on only
    /// after the task's `dates` rule, because a date off decides first.
    pub(crate) not_accepted: Option<NotAccepted>,
    /// For a linked run whose link has `.when_changed()`, unless the run ignores conditions: what
    /// to compare with the child's last success through the link.
    pub(crate) when_changed: Option<ComparedHandOver>,
}

/// What a link with `.when_changed()` compares.
#[derive(Debug)]
pub(crate) struct ComparedHandOver {
    /// The link's parents, in its order, which name the link.
    pub(crate) parents: Vec<&'static str>,
    /// The key of what they handed over to this run.
    pub(crate) key: String,
    /// Keys what they handed over to an earlier run the same way.
    pub(crate) key_of: HandedOverKey,
    /// The input hashes of the parent runs, in the link's order, which keep one input's
    /// hand-overs apart from another's ([`crate::task_waits`]).
    pub(crate) parent_input_hashes: Vec<Option<String>>,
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

/// What a linked run's parents handed over: their tasks, outputs and input hashes, in the link's
/// order.
#[derive(Debug)]
pub(crate) struct HandedOver {
    pub(crate) tasks: Vec<String>,
    pub(crate) outputs: Vec<Value>,
    pub(crate) input_hashes: Vec<Option<String>>,
}

/// Builds the run's input (for a linked run from what each parent handed over, in the link's
/// order, once the link's `.when` rule holds; otherwise the stored input), keys it, and, unless
/// the run ignores conditions, keys what the parents handed over for `.when_changed()` and tests
/// the input with the task's `accepts` rule. A run that ignores conditions does not call
/// the link's `.when` rule either.
pub(crate) fn evaluate(
    task: &RegisteredTask,
    input: Option<Value>,
    parents: Option<HandedOver>,
    ignore_conditions: bool,
) -> Result<Evaluated, NotEvaluated> {
    let name = task.spec.name;
    let mut when_changed = None;
    let input = match parents {
        Some(HandedOver { tasks, outputs, input_hashes }) => {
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
            if !ignore_conditions && let Some(key_of) = link.when_changed {
                let what = format!("the output types of the parents of {name}");
                let key = caught_as_not_evaluated(&what, || key_of(&outputs))?.map_err(link_data_unfit)?;
                let parents = link.parents.clone();
                when_changed = Some(ComparedHandOver { parents, key, key_of, parent_input_hashes: input_hashes });
            }
            caught_as_not_evaluated(&format!("the link to {name}"), || (link.adapt)(outputs))?
                .map_err(link_data_unfit)?
        }
        None => input.unwrap_or(Value::Null),
    };
    let KeyedInput { input, hash: input_hash, turn_value } =
        caught_as_not_evaluated(&format!("the input type of {name}"), || task.spec.key(input, false))?
            .map_err(NotEvaluated::BadInput)?;
    let mut prepared = Evaluated { input, input_hash, turn_value, not_accepted: None, when_changed };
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{HandedOver, evaluate};
    use crate::pipeline::{HandsOver as _, LinkSpec, MapExt as _, Parents, one_parent};
    use crate::registry::RegisteredTask;
    use crate::task::{FunctionBody, Run, Task, TaskSpec};

    #[derive(Debug, Clone, Copy)]
    struct Prices;

    impl Task for Prices {
        type Input = ();
        type Output = u32;
        const NAME: &'static str = "prices";
    }

    impl Parents<u32> for Prices {
        fn into_link(self) -> LinkSpec {
            one_parent(Self::NAME)
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct Report;

    impl Task for Report {
        type Input = String;
        type Output = ();
        const NAME: &'static str = "report";
    }

    fn report_after(link: impl Parents<String>) -> RegisteredTask {
        let body: FunctionBody = Arc::new(|_: Run, _: Value| Box::pin(async { Ok(Value::Null) }));
        RegisteredTask {
            spec: TaskSpec::function::<Report>(None, body),
            pipeline: "reports".to_owned(),
            links: vec![link.into_link()],
            needs: Vec::new(),
            waits: Vec::new(),
            schedules: Vec::new(),
            areas: std::collections::BTreeSet::new(),
        }
    }

    fn after_prices(output: u32) -> HandedOver {
        HandedOver { tasks: vec![Prices::NAME.to_owned()], outputs: vec![json!(output)], input_hashes: vec![None] }
    }

    #[test]
    fn a_link_with_an_input_hands_it_over_whatever_the_parents_returned() {
        let report = report_after(Prices.with_input("fixed".to_owned()));
        let evaluated = evaluate(&report, None, Some(after_prices(5)), false).unwrap();
        assert_eq!(evaluated.input, json!("fixed"));
        assert!(evaluated.when_changed.is_none(), "without .when_changed() there is nothing to compare");
    }

    #[test]
    fn a_link_that_runs_only_when_changed_keys_what_the_parents_handed_over() {
        let report = report_after(Prices.with_input("fixed".to_owned()).when_changed());
        let compared =
            |output| evaluate(&report, None, Some(after_prices(output)), false).unwrap().when_changed.unwrap();
        assert_eq!(compared(5).parents, [Prices::NAME]);
        assert_eq!(compared(5).key, compared(5).key);
        assert_ne!(compared(5).key, compared(6).key, "the parent's output decides, not the fixed input");
        assert_eq!((compared(5).key_of)(&[json!(5)]), Ok(compared(5).key), "an earlier output is keyed the same way");
        let ignoring = evaluate(&report, None, Some(after_prices(5)), true).unwrap();
        assert!(ignoring.when_changed.is_none(), "a run that ignores conditions compares nothing");
    }
}
