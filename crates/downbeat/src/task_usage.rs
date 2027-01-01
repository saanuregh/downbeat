//! `tasks`: the definition's tasks in a list and how to run one, and the refusals that point there
//! when a command names a task the definition lacks, or none.

use std::fmt::Write as _;

use crate::input_fields::{Field, Kind, field_of, fields};
use crate::registry::{RegisteredTask, Registry};
use crate::task::{FieldShape, Shape};

/// How alike a typed name and a task's name must be to suggest it: clap's own bar for its tips.
const CLOSE_ENOUGH: f64 = 0.7;

/// How wide a line of task names may grow before it wraps.
const LINE_WIDTH: usize = 100;

/// `tasks`: every pipeline's tasks, in the order written, one line each: name, tags and the doc's
/// first sentence.
pub(crate) fn list(registry: &Registry, binary: &str) -> String {
    let name_width = registry.tasks.keys().map(|name| name.len()).max().unwrap_or_default();
    let tag_width = registry.tasks.values().map(|task| tags(task).len()).max().unwrap_or_default();
    let mut text = String::new();
    for (pipeline, names) in registry.pipelines_as_written() {
        writeln!(text, "{pipeline}").ok();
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
    let mut text = format!("{}, in pipeline {}\n", spec.name, task.pipeline);
    if !task.areas.is_empty() {
        let names: Vec<&str> = task.areas.iter().map(|area| area.name()).collect();
        writeln!(text, "Access areas: {}", names.join(", ")).ok();
    }
    for line in spec.description.unwrap_or_default().lines() {
        writeln!(text, "{}", format!("  {line}").trim_end()).ok();
    }
    text.push('\n');
    text.push_str(&input(spec.takes_input, spec.input_shape()));
    text.push_str("\nStarts and conditions:\n");
    for line in crate::describe::triggers_and_conditions(registry, task) {
        writeln!(text, "  {line}").ok();
    }
    if task.off().is_some() {
        text.push_str("\nIt is off in this deployment: every start is refused, so there is no command to run it.\n");
        return text;
    }
    text.push('\n');
    text.push_str(
        "Each run is for a date: add --for-date <YYYY-MM-DD> for one date, or leave it out for its latest.\n",
    );
    if spec.supports_dry_run {
        text.push_str("It takes a dry run: add --dry-run to run-once.\n");
    }
    text.push('\n');
    let input = example_input(spec.takes_input, spec.input_shape())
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

/// The refusal when `run-once` or `start` names no task: every task's name, in the order written,
/// wrapped.
pub(crate) fn no_task_named(registry: &Registry, binary: &str) -> String {
    let mut text = "say which task to run. The tasks are:\n".to_owned();
    let mut line = String::new();
    for name in registry.tasks_as_written().map(|task| task.spec.name) {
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

/// A task's tags in the list: its input type, whether it reads its date, dry run, off and access
/// areas.
fn tags(task: &RegisteredTask) -> String {
    let spec = &task.spec;
    let mut tags = Vec::new();
    if spec.takes_input {
        tags.push(format!("input {}", spec.input_shape().type_name));
    }
    for (has, tag) in
        [(spec.reads_date, "reads date"), (spec.supports_dry_run, "dry run"), (task.off().is_some(), "off")]
    {
        if has {
            tags.push(tag.to_owned());
        }
    }
    if !task.areas.is_empty() {
        let names: Vec<&str> = task.areas.iter().map(|area| area.name()).collect();
        let label = if names.len() == 1 { "area" } else { "areas" };
        tags.push(format!("{label} {}", names.join(", ")));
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
    for (field, declared) in fields.iter().zip(&shape.fields) {
        let required = if is_required(field, declared) { "required" } else { "optional" };
        let description = one_line(field.description.as_deref().unwrap_or_default());
        let line =
            format!("  {:name_width$}  {required}  {:kind_width$}  {description}", field.name, kind_words(field));
        writeln!(text, "{}", line.trim_end()).ok();
    }
    text
}

/// Whether an input must hold the field. A form sends an `Option` left unset as `null`, so it asks for less.
fn is_required(field: &Field, declared: &FieldShape) -> bool {
    field.required || declared.is_required()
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
        .zip(&shape.fields)
        .filter(|(field, declared)| is_required(field, declared))
        .map(|(field, _)| format!("{}:{}", serde_json::Value::String(field.name.clone()), example_value(field)))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_option_read_by_a_function_is_required() {
        let field = |name: &str| FieldShape::new(name, "Option<u32>");
        let shape = Shape::with_fields("Limits", vec![field("limit").__read_by_function(), field("plain")]);
        let usage = input(true, &shape);
        let says = |line: &str, word: &str| line.split_whitespace().nth(1) == Some(word);
        assert!(says(usage.lines().nth(1).unwrap(), "required"), "{usage}");
        assert!(says(usage.lines().nth(2).unwrap(), "optional"), "{usage}");
        assert_eq!(example_input(true, &shape).unwrap(), r#"{"limit":"<whole number, 0 or more>"}"#);
    }

    #[test]
    fn list_and_usage_show_access_areas_only_when_declared() {
        use crate::access::AccessArea;
        use crate::definition::Definition;

        const PAYMENTS: AccessArea = AccessArea::named("payments");
        const INVOICING: AccessArea = AccessArea::named("invoicing");

        stub_tasks! {
            plain_task: () => (),
            one_area: () => (),
            two_areas: () => (),
        }

        let registry = Registry::build(
            Definition::new("UTC")
                .pipeline("billing", |p| {
                    p.access_area(PAYMENTS);
                    p.task(one_area);
                    p.task(two_areas).access_area(INVOICING);
                })
                .pipeline("ops", |p| {
                    p.task(plain_task);
                }),
        )
        .unwrap();

        let listed = list(&registry, "app");
        assert!(listed.contains("area payments]"), "{listed}");
        assert!(listed.contains("areas invoicing, payments]"), "{listed}");
        assert!(!listed.lines().find(|l| l.contains("plain_task")).unwrap().contains("area"), "{listed}");

        let plain_usage = usage(&registry, registry.task("plain_task").unwrap(), "app");
        assert!(!plain_usage.contains("Access areas:"), "{plain_usage}");
        assert!(plain_usage.starts_with("plain_task, in pipeline ops\n\n"), "{plain_usage}");

        let one_usage = usage(&registry, registry.task("one_area").unwrap(), "app");
        assert!(one_usage.starts_with("one_area, in pipeline billing\nAccess areas: payments\n\n"), "{one_usage}");

        let two_usage = usage(&registry, registry.task("two_areas").unwrap(), "app");
        assert!(
            two_usage.starts_with("two_areas, in pipeline billing\nAccess areas: invoicing, payments\n\n"),
            "{two_usage}"
        );
    }
}
