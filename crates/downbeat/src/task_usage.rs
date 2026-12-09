//! `tasks`: the definition's tasks in a list and how to run one, and the refusals that point there
//! when a command names a task the definition lacks, or none.

use std::fmt::Write as _;

use crate::console::forms::input::{Field, Kind, field_of, fields};
use crate::registry::{RegisteredTask, Registry};
use crate::task::{FieldShape, Shape};

/// How alike a typed name and a task's name must be to suggest it: clap's own bar for its tips.
const CLOSE_ENOUGH: f64 = 0.7;

/// How wide a line of task names may grow before it wraps.
const LINE_WIDTH: usize = 100;

/// `tasks`: every pipeline's tasks, sorted, one line each: name, tags and the doc's first sentence.
pub(crate) fn list(registry: &Registry, binary: &str) -> String {
    let name_width = registry.tasks.keys().map(|name| name.len()).max().unwrap_or_default();
    let tag_width = registry.tasks.values().map(|task| tags(task).len()).max().unwrap_or_default();
    let mut text = String::new();
    for (pipeline, names) in &registry.pipelines {
        writeln!(text, "{pipeline}").ok();
        let mut names = names.clone();
        names.sort_unstable();
        for task in names.iter().filter_map(|name| registry.task(name)) {
            let summary = task.spec.description.map_or_else(String::new, first_sentence);
            let line = format!("  {:name_width$}  {:tag_width$}  {summary}", task.spec.name, tags(task));
            writeln!(text, "{}", line.trim_end()).ok();
        }
    }
    writeln!(text, "Run `{binary} tasks <name>` to see how to run one.").ok();
    text
}

/// `tasks <name>`: what the task is, its input, what starts it, and commands to run it.
pub(crate) fn usage(registry: &Registry, task: &RegisteredTask, binary: &str) -> String {
    let spec = &task.spec;
    let kind = if spec.is_program() { " (program)" } else { "" };
    let mut text = format!("{}, in pipeline {}{kind}\n", spec.name, task.pipeline);
    for line in spec.description.unwrap_or_default().lines() {
        writeln!(text, "{}", format!("  {line}").trim_end()).ok();
    }
    text.push('\n');
    text.push_str(&input(spec.takes_input, &spec.input));
    text.push_str("\nStarts and conditions:\n");
    for line in crate::describe::triggers_and_conditions(registry, task) {
        writeln!(text, "  {line}").ok();
    }
    if task.off().is_some() {
        text.push_str("\nIt is off in this deployment: every start is refused, so there is no command to run it.\n");
        return text;
    }
    text.push('\n');
    if spec.dated {
        text.push_str(
            "Each run is for a date: add --for-date <YYYY-MM-DD> for one date, or leave it out for its latest.\n",
        );
    }
    if spec.supports_dry_run {
        text.push_str("It takes a dry run: add --dry-run to run-once.\n");
    }
    if spec.dated || spec.supports_dry_run {
        text.push('\n');
    }
    let input = example_input(spec.takes_input, &spec.input)
        .map_or_else(String::new, |json| format!(" --input '{}'", json.replace('\'', r"'\''")));
    let name = spec.name;
    writeln!(text, "Run it here, with no history or limits:\n  {binary} run-once {name}{input}").ok();
    writeln!(text, "Start it through the server; --preview changes nothing:").ok();
    writeln!(text, "  {binary} start {name}{input} --preview\n  {binary} start {name}{input}").ok();
    text
}

/// The refusal for a name the definition lacks: the closest task's name, when one is close, and
/// where to find the rest.
pub(crate) fn unknown_task(registry: &Registry, name: &str, binary: &str) -> String {
    let closest = registry
        .tasks
        .keys()
        .map(|task| (strsim::jaro(name, task), *task))
        .filter(|(likeness, _)| *likeness > CLOSE_ENOUGH)
        .max_by(|a, b| a.0.total_cmp(&b.0));
    let guess = closest.map_or_else(|| ".".to_owned(), |(_, task)| format!("; did you mean {task}?"));
    format!("there is no task named {name}{guess}\nRun `{binary} tasks` to list every task.")
}

/// The refusal when `run-once` or `start` names no task: every task's name, wrapped.
pub(crate) fn no_task_named(registry: &Registry, binary: &str) -> String {
    let mut text = "say which task to run. The tasks are:\n".to_owned();
    let mut line = String::new();
    for name in registry.tasks.keys() {
        if !line.is_empty() && line.len() + 2 + name.len() > LINE_WIDTH {
            writeln!(text, "{}", line.trim_end()).ok();
            line.clear();
        }
        write!(line, "  {name}").ok();
    }
    writeln!(text, "{line}").ok();
    write!(text, "Run `{binary} tasks <name>` to see how to run one.").ok();
    text
}

/// A task's tags in the list: its input type, dated, dry run, program and off.
fn tags(task: &RegisteredTask) -> String {
    let spec = &task.spec;
    let mut tags = Vec::new();
    if spec.takes_input {
        tags.push(format!("input {}", spec.input.type_name));
    }
    for (has, tag) in [
        (spec.dated, "dated"),
        (spec.supports_dry_run, "dry run"),
        (spec.is_program(), "program"),
        (task.off().is_some(), "off"),
    ] {
        if has {
            tags.push(tag.to_owned());
        }
    }
    if tags.is_empty() { String::new() } else { format!("[{}]", tags.join(", ")) }
}

/// The doc's first sentence, on one line.
fn first_sentence(description: &str) -> String {
    let paragraph = description.split("\n\n").next().unwrap_or_default();
    let paragraph = one_line(paragraph);
    match paragraph.find(". ") {
        Some(end) => paragraph[..=end].to_owned(),
        None => paragraph,
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The input section: none, a whole value of one type, or one row per field with the console's
/// words for its kind and every choice spelt out.
fn input(takes_input: bool, shape: &Shape) -> String {
    if !takes_input {
        return "Input: none\n".to_owned();
    }
    if shape.fields.is_empty() {
        let whole = whole_value(shape);
        let words =
            if matches!(whole.kind, Kind::Json(_)) { String::new() } else { format!(" ({})", kind_words(&whole)) };
        return format!("Input: {}, as JSON{words}\n", shape.type_name);
    }
    let fields = fields(shape, None);
    let name_width = fields.iter().map(|field| field.name.len()).max().unwrap_or_default();
    let kind_width = fields.iter().map(|field| kind_words(field).len()).max().unwrap_or_default();
    let mut text = format!("Input: {}, as JSON\n", shape.type_name);
    for field in &fields {
        let required = if field.required { "required" } else { "optional" };
        let description = one_line(field.description.as_deref().unwrap_or_default());
        let line =
            format!("  {:name_width$}  {required}  {:kind_width$}  {description}", field.name, kind_words(field));
        writeln!(text, "{}", line.trim_end()).ok();
    }
    text
}

/// A field's kind in words, with a choice's values spelt out.
fn kind_words(field: &Field) -> String {
    let quoted = |values: &[String]| values.iter().map(|value| format!("{value:?}")).collect::<Vec<_>>().join(", ");
    match &field.kind {
        Kind::Choice(values) => format!("one of {}", quoted(values)),
        Kind::Choices(values) => format!("any of {}", quoted(values)),
        _ => field.kind_words(),
    }
}

/// An input that is one value rather than a struct's fields, read as a form reads one field.
fn whole_value(shape: &Shape) -> Field {
    field_of(&FieldShape { type_name: shape.type_name.clone(), ..FieldShape::default() }, None)
}

/// An input to start from, as JSON: a struct's required fields in order, each a choice's first
/// value, an empty list, `false`, or a placeholder in angle brackets to replace.
fn example_input(takes_input: bool, shape: &Shape) -> Option<String> {
    if !takes_input {
        return None;
    }
    if shape.fields.is_empty() {
        return Some(example_value(&whole_value(shape)).to_string());
    }
    let pairs: Vec<String> = fields(shape, None)
        .iter()
        .filter(|field| field.required)
        .map(|field| format!("{}:{}", serde_json::Value::String(field.name.clone()), example_value(field)))
        .collect();
    Some(format!("{{{}}}", pairs.join(",")))
}

fn example_value(field: &Field) -> serde_json::Value {
    use serde_json::Value;
    match &field.kind {
        Kind::Boolean => Value::Bool(false),
        Kind::Choice(values) => values.first().map_or(Value::Null, |value| Value::String(value.clone())),
        Kind::Choices(_) => Value::Array(Vec::new()),
        Kind::Json(_) => Value::String(format!("<{} as JSON>", field.type_name)),
        _ => Value::String(format!("<{}>", field.kind_words())),
    }
}
