//! What the person answers in a backfill's preview: for each task it asks about, whether what it lacks
//! runs first, whether it goes without its conditions, or whether it is left out. The answers are
//! fields of the form itself, so the server keeps nothing between previews.

use maud::{Html, html};

use crate::backfill::choices::{Choices, can_run_first};
use crate::console::forms::Fields;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::BackfillView;

/// `choice.<task>` holds the answer for a task.
const CHOICE: &str = "choice.";
/// `lacks.<task>` holds the tasks it lacked when the preview asked, a space between them.
const LACKS: &str = "lacks.";
/// A task that runs first though nothing the backfill reaches lacks it, as a backfill started from the API
/// may have; once for each.
const ALSO_FIRST: &str = "also_first";
/// The choices the preview on the screen went by, as [`text`] writes them.
const PREVIEWED: &str = "previewed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    RunFirst,
    IgnoreConditions,
    LeaveOut,
    /// Leave the dates it is blocked on not done.
    AsIs,
}

impl Answer {
    pub(super) fn value(self) -> &'static str {
        match self {
            Answer::RunFirst => "run_first",
            Answer::IgnoreConditions => "ignore_conditions",
            Answer::LeaveOut => "leave_out",
            Answer::AsIs => "as_is",
        }
    }

    fn parse(value: &str) -> Option<Answer> {
        [Answer::RunFirst, Answer::IgnoreConditions, Answer::LeaveOut, Answer::AsIs]
            .into_iter()
            .find(|answer| answer.value() == value)
    }
}

/// The answers posted, in the order the page asked.
#[derive(Debug, Default)]
pub(super) struct Answers {
    /// Each task answered for, with its answer.
    chosen: Vec<(String, Answer)>,
    /// Each task the page asked about, with what it lacked.
    lacked: Vec<(String, Vec<String>)>,
    also_first: Vec<String>,
}

impl Answers {
    pub(super) fn posted(fields: &Fields) -> Answers {
        let named = |prefix| fields.iter().filter_map(move |(name, value)| Some((name.strip_prefix(prefix)?, value)));
        let answers = named(CHOICE).filter_map(|(task, value)| Some((task.to_owned(), Answer::parse(value)?)));
        let lacks = named(LACKS)
            .map(|(task, value)| (task.to_owned(), value.split_whitespace().map(str::to_owned).collect::<Vec<_>>()));
        Answers {
            chosen: answers.collect(),
            lacked: lacks.collect(),
            also_first: fields.all(ALSO_FIRST).map(str::to_owned).collect(),
        }
    }

    pub(super) fn of(&self, task: &str) -> Option<Answer> {
        self.chosen.iter().find(|(name, _)| name == task).map(|(_, answer)| *answer)
    }

    /// What `task` lacked when the page asked about it; `None` when it did not.
    pub(super) fn lacked(&self, task: &str) -> Option<&[String]> {
        self.lacked.iter().find(|(name, _)| name == task).map(|(_, lacks)| lacks.as_slice())
    }

    /// What the preview asks `task` about, which is `missing` now: with it, what already runs first for the
    /// task, which would not any more without its name here.
    pub(super) fn lacks(&self, task: &str, missing: Vec<String>, can_run_first: impl Fn(&str) -> bool) -> Vec<String> {
        let mut lacks = self.lacked(task).unwrap_or_default().to_vec();
        if missing.is_empty() {
            return lacks;
        }
        let runs_first = self.of(task) == Some(Answer::RunFirst);
        lacks.retain(|other| runs_first && !missing.contains(other) && can_run_first(other));
        lacks.extend(missing);
        lacks
    }

    /// The answers as a backfill of `task` takes them. What a task that runs first itself lacks goes
    /// before it. An answer for a task that the others leave the backfill without is dropped, as is one that
    /// a backfill of `task` cannot follow, given when it was to start with another.
    pub(super) fn choices(&self, registry: &Registry, task: &RegisteredTask) -> Choices {
        let can_run_first = |first: &&String| can_run_first(registry, task, first);
        let also_first = self.also_first.iter().filter(can_run_first).cloned().collect();
        let mut choices = Choices { run_first: also_first, ..Choices::default() };
        let mut lacking = Vec::new();
        for (name, answer) in &self.chosen {
            match answer {
                Answer::RunFirst => lacking.push(name),
                Answer::IgnoreConditions => choices.ignore_conditions_of.push(name.clone()),
                Answer::LeaveOut => choices.leave_out.push(name.clone()),
                Answer::AsIs => {}
            }
        }
        // By name, so that the order the page posts them in changes nothing.
        lacking.sort();
        // What runs first for one task may bring in another with an answer of its own.
        while let Some(next) = lacking.iter().position(|name| choices.reaches(registry, task, name)) {
            let name = lacking.remove(next);
            for lacked in self.lacked(name).unwrap_or_default().iter().filter(can_run_first) {
                let first = &mut choices.run_first;
                let at = first.iter().position(|first| first == name).unwrap_or(first.len());
                match first.iter().position(|first| first == lacked) {
                    Some(already) if already < at => {}
                    Some(later) => first[at..=later].rotate_right(1),
                    None => first.insert(at, lacked.clone()),
                }
            }
        }
        choices.keep_reached(registry, task);
        choices
    }

    /// The answers that gave `earlier` its choices, as hidden fields. A task that ran first answers for each
    /// task that needs or waits for it; one that none does runs first again all the same.
    pub(super) fn again(registry: &Registry, task: &RegisteredTask, earlier: &BackfillView) -> Html {
        let (run_first, cannot): (Vec<&String>, Vec<&String>) =
            earlier.run_first.iter().partition(|first| can_run_first(registry, task, first));
        let mut fields: Vec<(String, String)> = Vec::new();
        let named = [(Answer::IgnoreConditions, &earlier.ignore_conditions_of), (Answer::LeaveOut, &earlier.leave_out)];
        for (answer, names) in named {
            fields.extend(names.iter().map(|name| (choice_field(name), answer.value().to_owned())));
        }
        let begins = run_first.iter().filter_map(|name| registry.task(name)).chain([task]);
        let after = begins.clone().flat_map(|first| registry.follow_ons(first.spec.name));
        let reached = begins.chain(after.filter_map(|after| registry.task(after.task)));
        let mut answers_for: Vec<&str> = Vec::new();
        for task in reached {
            let facts = task.needs.iter().chain(&task.waits).map(|fact| fact.task);
            let first: Vec<&str> = facts.filter(|other| run_first.iter().any(|first| first == other)).collect();
            let field = choice_field(task.spec.name);
            if !first.is_empty() && !fields.iter().any(|(name, _)| *name == field) {
                fields.push((field, Answer::RunFirst.value().to_owned()));
                fields.push((format!("{LACKS}{}", task.spec.name), first.join(" ")));
                answers_for.extend(first);
            }
        }
        let also = run_first.into_iter().filter(|first| !answers_for.contains(&first.as_str()));
        fields.extend(also.map(|first| (ALSO_FIRST.to_owned(), first.clone())));
        html! {
            @for (name, value) in fields {
                input type="hidden" name=(name) value=(value);
            }
            @if !cannot.is_empty() {
                p.muted data-test="cannot-run-first" {
                    "No longer able to run first: "
                    (cannot.into_iter().map(String::as_str).collect::<Vec<_>>().join(", ")) "."
                }
            }
        }
    }

    /// The answers the preview does not ask for, as hidden fields, so that they are not lost: for a task it
    /// has not `asked` about, such as one that follows a task left out.
    pub(super) fn not_asked(&self, asked: impl Fn(&str) -> bool) -> Html {
        html! {
            @for (task, answer) in self.chosen.iter().filter(|(task, _)| !asked(task)) {
                input type="hidden" name=(choice_field(task)) value=(answer.value());
            }
            @for first in &self.also_first {
                input type="hidden" name=(ALSO_FIRST) value=(first);
            }
        }
    }

    /// Whether `name` is a field of the preview's own, which it writes anew.
    pub(super) fn is_field(name: &str) -> bool {
        name == PREVIEWED || name == ALSO_FIRST || name.starts_with(CHOICE) || name.starts_with(LACKS)
    }

    /// The answers as hidden fields, for the form Back shows again.
    pub(super) fn carried(fields: &Fields) -> Html {
        html! {
            @for (name, value) in fields.iter().filter(|(name, _)| Answers::is_field(name)) {
                input type="hidden" name=(name) value=(value);
            }
        }
    }
}

/// The choices as one text, the same for the same choices.
fn text(choices: &Choices) -> String {
    let sorted = |names: &[String]| {
        let mut names = names.to_vec();
        names.sort();
        names.join(" ")
    };
    let Choices { run_first, ignore_conditions_of, leave_out } = choices;
    format!("{}, {}, {}", run_first.join(" "), sorted(ignore_conditions_of), sorted(leave_out))
}

/// Whether the preview the person confirmed went by these choices.
pub(super) fn are_previewed(choices: &Choices, fields: &Fields) -> bool {
    fields.get(PREVIEWED) == Some(&text(choices))
}

/// The hidden field that says which choices a preview goes by.
pub(super) fn previewed(choices: &Choices) -> Html {
    html! { input type="hidden" name=(PREVIEWED) value=(text(choices)); }
}

pub(super) fn choice_field(task: &str) -> String {
    format!("{CHOICE}{task}")
}

/// The hidden field that says what `task` lacks.
pub(super) fn lacks_field(task: &str, lacks: &[String]) -> Html {
    html! { input type="hidden" name=(format!("{LACKS}{task}")) value=(lacks.join(" ")); }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::Value;

    use super::*;
    use crate::Definition;
    use crate::pipeline::{LinkSpec, Parents, TaskFacts as _, one_parent_ignored};
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};

    macro_rules! tasks {
        ($($task:ident)+) => {$(
            #[allow(non_camel_case_types)]
            #[derive(Clone, Copy)]
            struct $task;
            impl Task for $task {
                type Input = ();
                type Output = ();
                const NAME: &'static str = stringify!($task);
            }
            impl RunsWith<()> for $task {
                fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
                    TaskSpec::function::<Self>(None, Arc::new(|_, _| Box::pin(async { Ok(Value::Null) })))
                }
            }
            impl Parents<()> for $task {
                fn into_link(self) -> LinkSpec {
                    one_parent_ignored(Self::NAME)
                }
            }
        )+};
    }
    tasks! { archive load chart report minutes feed cache }

    /// The choices these fields give a backfill of `archive`: `load` waits for `minutes`, which waits for
    /// `feed`, and `chart` waits for `feed` too. `report` waits for `load`.
    fn choices(posted: &str) -> Choices {
        choices_of("archive", posted)
    }

    fn choices_of(task: &str, posted: &str) -> Choices {
        let definition = Definition::new("UTC").pipeline("files", |p| {
            p.task(feed);
            p.task(cache);
            p.task(minutes).waits_for(feed.done_on_same_date());
            p.task(archive);
            p.task(load).after(archive).waits_for(minutes.done_on_same_date());
            p.task(chart).after(archive).waits_for(feed.done_on_same_date());
            p.task(report).after(archive).waits_for(load.done_on_same_date());
        });
        let registry = Registry::build(definition).unwrap();
        Answers::posted(&Fields::parse(posted.as_bytes())).choices(&registry, registry.task(task).unwrap())
    }

    #[test]
    fn an_answer_the_backfill_cannot_follow_from_where_it_starts_now_is_dropped() {
        for answer in ["choice.report=run_first&lacks.report=load", "also_first=load"] {
            assert_eq!(choices_of("report", answer).run_first, ["load"], "{answer}");
            assert_eq!(choices(answer), Choices::default(), "{answer}: load follows archive already");
        }
        let left_out = "choice.report=leave_out";
        assert_eq!(choices(left_out).leave_out, ["report"]);
        assert_eq!(choices_of("report", left_out), Choices::default(), "it starts with it now");
    }

    #[test]
    fn a_task_still_blocked_keeps_what_already_runs_first_for_it() {
        let lacks = |posted: &str, missing: &[&str]| {
            let missing = missing.iter().map(|name| (*name).to_owned()).collect();
            Answers::posted(&Fields::parse(posted.as_bytes())).lacks("load", missing, |other| other != "cache")
        };
        let first = "choice.load=run_first&lacks.load=minutes+feed+cache";
        assert_eq!(lacks(first, &["minutes"]), ["feed", "minutes"], "cache can no longer run first");
        assert_eq!(lacks(first, &["chart", "feed"]), ["minutes", "chart", "feed"]);
        assert_eq!(lacks(first, &[]), ["minutes", "feed", "cache"], "answered: the words stay as they were");
        assert_eq!(lacks("choice.load=ignore_conditions&lacks.load=feed", &["minutes"]), ["minutes"]);
        assert_eq!(lacks("", &["minutes"]), ["minutes"]);
    }

    #[test]
    fn what_runs_first_goes_before_what_lacks_it_in_whatever_order_it_was_answered() {
        let of_load = "choice.load=run_first&lacks.load=minutes";
        let of_minutes = "choice.minutes=run_first&lacks.minutes=feed";
        let of_chart = "choice.chart=run_first&lacks.chart=feed";
        assert_eq!(choices(of_load).run_first, ["minutes"]);
        for posted in [
            format!("{of_load}&{of_minutes}&{of_chart}"),
            format!("{of_chart}&{of_minutes}&{of_load}"),
            format!("also_first=minutes&{of_minutes}"),
        ] {
            assert_eq!(choices(&posted).run_first, ["feed", "minutes"], "{posted}");
        }
        assert_eq!(choices(&format!("also_first=cache&{of_load}")).run_first, ["cache", "minutes"]);
        let left_out = choices(&format!("choice.load=leave_out&{of_minutes}"));
        assert!(left_out.run_first.is_empty(), "nothing needs minutes now, nor what it lacks: {left_out:?}");
        assert_eq!(left_out.leave_out, ["load"]);
    }

    #[test]
    fn a_backfill_is_confirmed_only_as_it_was_previewed() {
        let answers = "choice.load=leave_out&choice.chart=ignore_conditions";
        let shown = previewed(&choices(answers)).into_string();
        let shown = shown.split("value=\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap();
        let confirmed = |posted: &str| {
            are_previewed(&choices(posted), &Fields::parse(format!("{posted}&previewed={shown}").as_bytes()))
        };
        assert!(confirmed("choice.chart=ignore_conditions&choice.load=leave_out"));
        assert!(confirmed(&format!("{answers}&choice.minutes=as_is")), "an answer that changes no run");
        assert!(!confirmed("choice.load=leave_out"));
        assert!(!are_previewed(&choices(""), &Fields::parse(b"")), "a form with no preview yet");
    }
}
