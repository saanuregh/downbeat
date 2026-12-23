//! A task's input or output as form controls, shared by Start, Backfill and Mark as succeeded: one
//! control per field of the value's shape ([`input`](super::input)), a JSON box for a value without
//! fields, or nothing for a task that takes or returns none. Controls are named `input.<field>` or
//! `output.<field>`, and the box `input_json` or `output_json`, so they never meet the action's own
//! fields, such as `note` or `csrf`.

use maud::{Markup, html};
use serde_json::Value;

use super::Fields;
use super::input::{
    self, Current, Field, FieldError, FieldErrors, Kind, input_from_form, input_from_json_box, local_date_time,
};
use crate::console::components::{error_id, field_error};
use crate::rpc::types::TaskView;
use crate::task::Shape;
use crate::zone::IanaZone;

/// Which of a task's values a form edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Input,
    Output,
}

impl Side {
    /// What starts every control's name.
    fn prefix(self) -> &'static str {
        match self {
            Side::Input => "input.",
            Side::Output => "output.",
        }
    }

    /// The JSON box's name, for a value whose shape has no fields.
    fn json_box(self) -> &'static str {
        match self {
            Side::Input => "input_json",
            Side::Output => "output_json",
        }
    }

    /// What starts every control's `id` and `data-test` hook.
    fn hook(self) -> &'static str {
        match self {
            Side::Input => "input",
            Side::Output => "output",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Side::Input => "Input",
            Side::Output => "Output",
        }
    }
}

/// How a task's input or output is edited.
#[derive(Debug, Clone)]
pub(crate) struct ShapeForm {
    side: Side,
    controls: Controls,
}

#[derive(Debug, Clone)]
enum Controls {
    /// The task takes or returns nothing.
    None,
    Fields(Vec<Field>),
    /// The shape has no fields: its JSON, written out.
    Json(String),
}

impl ShapeForm {
    /// The form for `task`'s input, filled from `earlier` when given.
    pub(crate) fn input(task: &TaskView, earlier: Option<&Value>) -> ShapeForm {
        ShapeForm::of(Side::Input, &task.input_shape, earlier)
    }

    /// The form for a static in-memory `Shape`, avoiding `Shape -> Value -> Shape` round-trips.
    pub(crate) fn from_shape(side: Side, shape: &Shape, earlier: Option<&Value>) -> ShapeForm {
        let controls = if shape.type_name == "()" {
            Controls::None
        } else {
            let fields = input::fields(shape, earlier);
            if fields.is_empty() {
                Controls::Json(earlier.filter(|value| !value.is_null()).map_or_else(String::new, Value::to_string))
            } else {
                Controls::Fields(fields)
            }
        };
        ShapeForm { side, controls }
    }

    fn of(side: Side, shape: &Value, earlier: Option<&Value>) -> ShapeForm {
        match serde_json::from_value::<Shape>(shape.clone()) {
            Ok(shape) => ShapeForm::from_shape(side, &shape, earlier),
            Err(_) => ShapeForm { side, controls: Controls::Json(earlier.map_or_else(String::new, Value::to_string)) },
        }
    }

    /// Whether the form has no controls, for a task that takes or returns nothing.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.controls, Controls::None)
    }

    /// The value the posted `fields` give, read in `zone`; `Value::Null` for a task that takes or
    /// returns nothing.
    pub(crate) fn read(&self, fields: &Fields, zone: &IanaZone) -> Result<Value, FieldErrors> {
        let json_box = self.side.json_box();
        match &self.controls {
            Controls::None => Ok(Value::Null),
            Controls::Fields(form) => input_from_form(form, &self.posted(fields), zone),
            Controls::Json(_) => input_from_json_box(fields.get(json_box).unwrap_or_default())
                .map_err(|_| FieldErrors(vec![(json_box.to_owned(), FieldError::Json)])),
        }
    }

    /// The same form, showing what was posted, such as after an error.
    pub(crate) fn refilled(mut self, fields: &Fields) -> ShapeForm {
        let posted = self.posted(fields);
        match &mut self.controls {
            Controls::None => {}
            Controls::Fields(form) => input::refill(form, &posted),
            Controls::Json(text) => fields.get(self.side.json_box()).unwrap_or_default().clone_into(text),
        }
        self
    }

    /// The posted controls of this form, by field name.
    fn posted(&self, fields: &Fields) -> Vec<(String, String)> {
        let prefix = self.side.prefix();
        fields
            .iter()
            .filter_map(|(name, value)| Some((name.strip_prefix(prefix)?.to_owned(), value.to_owned())))
            .collect()
    }
}

/// The controls of `form`, each with its error from `errors`. Date-times show in `zone`.
pub(crate) fn shape_controls(form: &ShapeForm, errors: &FieldErrors, zone: &IanaZone) -> Markup {
    let side = form.side;
    html! {
        @match &form.controls {
            Controls::None => {}
            Controls::Json(text) => {
                @let json_error = errors.of(side.json_box());
                @let json_id = format!("{}-json", side.hook());
                label for=(json_id.as_str()) { (side.label()) " " span.muted { "JSON" } }
                textarea
                    id=(json_id.as_str())
                    name=(side.json_box())
                    rows="4"
                    data-test=(json_id.as_str())
                    aria-invalid=[json_error.is_some().then_some("true")]
                    aria-describedby=[json_error.is_some().then(|| error_id(&json_id))]
                {
                    (text)
                }
                (field_error(&json_id, json_error))
            }
            Controls::Fields(fields) => {
                @for field in fields {
                    (control(side, field, errors.of(&field.name), zone))
                }
            }
        }
    }
}

fn control(side: Side, field: &Field, error: Option<FieldError>, zone: &IanaZone) -> Markup {
    let id = format!("{}-{}", side.hook(), field.name);
    let name = format!("{}{}", side.prefix(), field.name);
    let words = field.type_words();
    let invalid = error.is_some().then_some("true");
    let described_by = error.is_some().then(|| error_id(&id));
    let described_by = described_by.as_deref();
    let notes = html! {
        @if let Some(description) = &field.description {
            p.hint { (description.as_str()) }
        }
        (field_error(&id, error))
    };
    let text = match &field.current {
        Current::Text(text) if field.kind == Kind::DateTime => local_date_time(text, zone),
        Current::Text(text) => text.clone(),
        Current::Picked(_) | Current::Unset => String::new(),
    };
    let input = match &field.kind {
        Kind::Choices(values) => {
            let picked = match &field.current {
                Current::Picked(values) => Some(values),
                Current::Text(_) | Current::Unset => None,
            };
            return html! {
                fieldset.choices id=(id.as_str()) aria-describedby=[described_by] {
                    legend { (field.name.as_str()) " " span.muted { (words) } }
                    @if picked.is_some() {
                        input type="hidden" name=(name.as_str()) value="";
                    }
                    @for value in values {
                        @let checked = picked.is_some_and(|picked| picked.contains(value));
                        label.choice {
                            input
                                type="checkbox"
                                name=(name.as_str())
                                value=(value.as_str())
                                checked[checked]
                                data-test=(id.as_str())
                                aria-invalid=[invalid];
                            (value.as_str())
                        }
                    }
                    (notes)
                }
            };
        }
        Kind::Boolean if field.required => html! {
            input
                id=(id.as_str())
                type="checkbox"
                name=(name.as_str())
                value="true"
                checked[text == "true"]
                data-test=(id.as_str());
        },
        // A checkbox cannot say "unset", so an optional yes or no is a choice of three.
        Kind::Boolean => html! {
            select id=(id.as_str()) name=(name.as_str()) data-test=(id.as_str()) aria-invalid=[invalid] aria-describedby=[described_by] {
                @for (value, label) in [("", "—"), ("true", "yes"), ("false", "no")] {
                    option value=(value) selected[text == value] { (label) }
                }
            }
        },
        Kind::Choice(values) => html! {
            select id=(id.as_str()) name=(name.as_str()) data-test=(id.as_str()) aria-invalid=[invalid] aria-describedby=[described_by] {
                @if !field.required || text.is_empty() {
                    option value="" { "—" }
                }
                @for value in values {
                    option value=(value.as_str()) selected[*value == text] { (value.as_str()) }
                }
            }
        },
        Kind::Json(_) => html! {
            textarea id=(id.as_str()) name=(name.as_str()) rows="3" data-test=(id.as_str()) aria-invalid=[invalid] aria-describedby=[described_by] {
                (text)
            }
        },
        kind => text_control(kind, &id, &name, &text, described_by),
    };
    html! {
        label for=(id.as_str()) { (field.name.as_str()) " " span.muted { (words) } }
        (input)
        (notes)
    }
}

/// A one-line control: a date, a time, a date and time, or text; `described_by` is the id of its
/// error, if it has one.
fn text_control(kind: &Kind, id: &str, name: &str, text: &str, described_by: Option<&str>) -> Markup {
    // A browser's date and time control holds milliseconds at most, so a finer time is shown as
    // text, which reads back the same.
    let fraction = text.split_once('.').map_or(0, |(_, fraction)| fraction.len());
    let control = match kind {
        Kind::Date => "date",
        Kind::Time if fraction <= 3 => "time",
        Kind::DateTime if fraction <= 3 => "datetime-local",
        _ => "text",
    };
    let step = match kind {
        Kind::Time | Kind::DateTime if fraction > 0 => Some("0.001"),
        Kind::Time | Kind::DateTime => Some("1"),
        _ => None,
    };
    html! {
        input
            id=(id)
            type=(control)
            name=(name)
            value=(text)
            step=[step]
            data-test=(id)
            aria-invalid=[described_by.is_some().then_some("true")]
            aria-describedby=[described_by];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{FieldShape, Shape};

    fn market_shape() -> Shape {
        let mut holidays = FieldShape::new("holidays_of", "Vec<Market>");
        holidays.values = vec!["nse".to_owned(), "bse".to_owned(), "MCX".to_owned()];
        holidays.list = true;
        holidays.description = Some("Markets whose holidays count too.".to_owned());
        Shape::with_fields("MarketDay", vec![holidays])
    }

    #[test]
    fn choices_render_in_fieldset_with_wrapped_checkboxes_and_valid_aria() {
        let shape = market_shape();

        let unset = ShapeForm::from_shape(Side::Input, &shape, None);
        let rendered = shape_controls(&unset, &FieldErrors::default(), &IanaZone::UTC).into_string();
        assert!(rendered.contains(r#"<fieldset class="choices" id="input-holidays_of">"#), "{rendered}");
        assert!(rendered.contains(r#"<legend>holidays_of <span class="muted">any of 3</span></legend>"#), "{rendered}");
        assert!(!rendered.contains(r#"<label for="input-holidays_of">"#), "no dangling label for: {rendered}");
        assert!(!rendered.contains(r#"type="hidden""#), "unset choices emit no empty sentinel: {rendered}");
        assert!(
            rendered.contains(
                r#"<label class="choice"><input type="checkbox" name="input.holidays_of" value="nse" data-test="input-holidays_of">nse</label>"#
            ),
            "{rendered}"
        );
        assert!(rendered.contains(r#"<p class="hint">Markets whose holidays count too.</p></fieldset>"#), "{rendered}");

        let picked = ShapeForm::from_shape(Side::Input, &shape, Some(&serde_json::json!({ "holidays_of": ["bse"] })));
        let errors = FieldErrors(vec![("holidays_of".to_owned(), FieldError::ChooseOne)]);
        let rendered = shape_controls(&picked, &errors, &IanaZone::UTC).into_string();
        assert!(
            rendered.contains(
                r#"<fieldset class="choices" id="input-holidays_of" aria-describedby="input-holidays_of-error">"#
            ),
            "described by its error, with no aria-invalid: {rendered}"
        );
        assert!(rendered.contains(r#"<input type="hidden" name="input.holidays_of" value="">"#), "{rendered}");
        assert!(
            rendered.contains(
                r#"<label class="choice"><input type="checkbox" name="input.holidays_of" value="bse" checked data-test="input-holidays_of" aria-invalid="true">bse</label>"#
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(r#"<p class="field-error" id="input-holidays_of-error" data-test="field-error">"#),
            "{rendered}"
        );
        assert!(rendered.ends_with("</fieldset>"), "hint and error stay inside fieldset: {rendered}");
    }
}
