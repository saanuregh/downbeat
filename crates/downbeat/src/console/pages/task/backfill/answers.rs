//! What the person answers in a backfill's preview: for each task it asks about, whether what it lacks
//! runs first, whether it goes without its conditions, or whether it is left out. The answers are
//! fields of the form itself, so the server keeps nothing between previews.

use maud::{Html, html};

use crate::backfill::choices::Choices;
use crate::console::forms::Fields;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::BackfillView;

/// `choice.<task>` holds the answer for a task.
const CHOICE: &str = "choice.";
/// `lacks.<task>` holds the tasks it lacked when the preview asked, a space between them.
const LACKS: &str = "lacks.";
/// The answers the preview on the screen went by, as [`Answers::text`] writes them.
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
pub(super) struct Answers(Vec<(String, Answer)>, Vec<(String, Vec<String>)>);

impl Answers {
    pub(super) fn posted(fields: &Fields) -> Answers {
        let named = |prefix| fields.iter().filter_map(move |(name, value)| Some((name.strip_prefix(prefix)?, value)));
        let answers = named(CHOICE).filter_map(|(task, value)| Some((task.to_owned(), Answer::parse(value)?)));
        let lacks = named(LACKS)
            .map(|(task, value)| (task.to_owned(), value.split_whitespace().map(str::to_owned).collect::<Vec<_>>()));
        Answers(answers.collect(), lacks.collect())
    }

    pub(super) fn of(&self, task: &str) -> Option<Answer> {
        self.0.iter().find(|(name, _)| name == task).map(|(_, answer)| *answer)
    }

    /// What `task` lacked when the page asked about it; `None` when it did not.
    pub(super) fn lacked(&self, task: &str) -> Option<&[String]> {
        self.1.iter().find(|(name, _)| name == task).map(|(_, lacks)| lacks.as_slice())
    }

    /// The answers as a backfill of `task` takes them. What a task that runs first itself lacks goes
    /// before it. An answer for a task that another answer took out of the backfill is dropped.
    pub(super) fn choices(&self, registry: &Registry, task: &RegisteredTask) -> Choices {
        let mut choices = Choices::default();
        for (name, answer) in &self.0 {
            match answer {
                Answer::RunFirst => {
                    let before = choices.run_first.iter().position(|first| first == name);
                    let at = before.unwrap_or(choices.run_first.len());
                    let new = self.lacked(name).unwrap_or_default().iter();
                    let new: Vec<String> = new.filter(|lacked| !choices.run_first.contains(lacked)).cloned().collect();
                    choices.run_first.splice(at..at, new);
                }
                Answer::IgnoreConditions => choices.ignore_conditions_of.push(name.clone()),
                Answer::LeaveOut => choices.leave_out.push(name.clone()),
                Answer::AsIs => {}
            }
        }
        choices.keep_reached(registry, task);
        choices
    }

    /// The answers that gave `earlier` its choices, as hidden fields. A task that ran first answers for each
    /// task that needs or waits for it.
    pub(super) fn again(registry: &Registry, task: &RegisteredTask, earlier: &BackfillView) -> Html {
        let mut fields: Vec<(String, String)> = Vec::new();
        let named = [(Answer::IgnoreConditions, &earlier.ignore_conditions_of), (Answer::LeaveOut, &earlier.leave_out)];
        for (answer, names) in named {
            fields.extend(names.iter().map(|name| (choice_field(name), answer.value().to_owned())));
        }
        let begins = earlier.run_first.iter().filter_map(|name| registry.task(name)).chain([task]);
        let after = begins.clone().flat_map(|first| registry.follow_ons(first.spec.name));
        let reached = begins.chain(after.filter_map(|after| registry.task(after.task)));
        for task in reached {
            let facts = task.needs.iter().chain(&task.waits).map(|fact| fact.task);
            let first: Vec<&str> = facts.filter(|other| earlier.run_first.iter().any(|first| first == other)).collect();
            let field = choice_field(task.spec.name);
            if !first.is_empty() && !fields.iter().any(|(name, _)| *name == field) {
                fields.push((field, Answer::RunFirst.value().to_owned()));
                fields.push((format!("{LACKS}{}", task.spec.name), first.join(" ")));
            }
        }
        html! {
            @for (name, value) in fields {
                input type="hidden" name=(name) value=(value);
            }
        }
    }

    fn text(&self) -> String {
        self.0.iter().map(|(task, answer)| format!("{task}={}", answer.value())).collect::<Vec<_>>().join(" ")
    }

    /// Whether the preview the person confirmed went by these answers.
    pub(super) fn are_previewed(&self, fields: &Fields) -> bool {
        fields.get(PREVIEWED).unwrap_or_default() == self.text()
    }

    /// The hidden field that says which answers this preview goes by.
    pub(super) fn previewed(&self) -> Html {
        html! { input type="hidden" name=(PREVIEWED) value=(self.text()); }
    }

    /// Whether `name` is a field of the preview's own, which it writes anew.
    pub(super) fn is_field(name: &str) -> bool {
        name == PREVIEWED || name.starts_with(CHOICE) || name.starts_with(LACKS)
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

pub(super) fn choice_field(task: &str) -> String {
    format!("{CHOICE}{task}")
}

/// The hidden field that says what `task` lacks.
pub(super) fn lacks_field(task: &str, lacks: &[String]) -> Html {
    html! { input type="hidden" name=(format!("{LACKS}{task}")) value=(lacks.join(" ")); }
}

#[cfg(test)]
mod tests {
    use super::{Answer, Answers};
    use crate::console::forms::Fields;

    #[test]
    fn an_answer_is_confirmed_only_as_it_was_previewed() {
        let posted = |previewed: &str| {
            Fields::parse(
                format!("choice.load=leave_out&choice.clear=&lacks.load=a+b&previewed={previewed}").as_bytes(),
            )
        };
        let answers = Answers::posted(&posted(""));
        assert_eq!((answers.of("load"), answers.of("clear")), (Some(Answer::LeaveOut), None));
        assert_eq!(answers.lacked("load"), Some(&["a".to_owned(), "b".to_owned()][..]));
        assert!(!answers.are_previewed(&posted("")));
        assert!(answers.are_previewed(&posted("load%3Dleave_out")));
    }
}
