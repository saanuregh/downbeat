//! A job's input or output as form controls, shared by Start, Backfill and Mark as succeeded: one
//! control per field of the value's shape ([`input`](super::input)), a JSON box for a value without
//! fields, or nothing for a job that takes or returns none. Controls are named `input.<field>` or
//! `output.<field>`, and the box `input_json` or `output_json`, so they never meet the action's own
//! fields, such as `note` or `csrf`.

use chrono_tz::Tz;
use serde_json::Value;
use topcoat::context::Cx;
use topcoat::view::{View, component, view};

use super::Fields;
use super::input::{
    self, Current, Field, FieldError, FieldErrors, Kind, input_from_form, input_from_json_box, local_date_time,
};
use crate::job::Shape;
use crate::rpc::types::JobView;

/// Which of a job's values a form edits.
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

/// How a job's input or output is edited.
#[derive(Debug, Clone)]
pub(crate) struct ShapeForm {
    side: Side,
    controls: Controls,
}

#[derive(Debug, Clone)]
enum Controls {
    /// The job takes or returns nothing.
    None,
    Fields(Vec<Field>),
    /// The shape has no fields: its JSON, written out.
    Json(String),
}

impl ShapeForm {
    /// The form for `job`'s input, filled from `earlier` when given.
    pub(crate) fn input(job: &JobView, earlier: Option<&Value>) -> ShapeForm {
        ShapeForm::of(Side::Input, &job.input_shape, Some(&job.input_schema), earlier)
    }

    /// The form for `job`'s output, filled from `earlier` when given.
    pub(crate) fn output(job: &JobView, earlier: Option<&Value>) -> ShapeForm {
        ShapeForm::of(Side::Output, &job.output_shape, None, earlier)
    }

    /// `schema` is the shape's JSON Schema when the caller has it already.
    fn of(side: Side, shape: &Value, schema: Option<&Value>, earlier: Option<&Value>) -> ShapeForm {
        let controls = match serde_json::from_value::<Shape>(shape.clone()) {
            Err(_) => Controls::Json(earlier.map_or_else(String::new, Value::to_string)),
            Ok(shape) if shape.type_name == "()" => Controls::None,
            Ok(shape) => {
                let schema = schema.cloned().unwrap_or_else(|| shape.json_schema());
                let fields = input::fields(&shape, &schema, earlier);
                if fields.is_empty() {
                    Controls::Json(earlier.filter(|value| !value.is_null()).map_or_else(String::new, Value::to_string))
                } else {
                    Controls::Fields(fields)
                }
            }
        };
        ShapeForm { side, controls }
    }

    /// Whether the form has no controls, for a job that takes or returns nothing.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.controls, Controls::None)
    }

    /// The value the posted `fields` give, read in `zone`; `Value::Null` for a job that takes or
    /// returns nothing.
    pub(crate) fn read(&self, fields: &Fields, zone: Tz) -> Result<Value, FieldErrors> {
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
#[component]
pub(crate) async fn shape_controls(
    cx: &Cx,
    form: ShapeForm,
    errors: FieldErrors,
    zone: Tz,
) -> topcoat::Result<impl View> {
    let side = form.side;
    let json_error = errors.of(side.json_box()).map(|error| error.to_string());
    let json_id = format!("{}-json", side.hook());
    Ok(view! {
        match form.controls {
            Controls::None => "",
            Controls::Json(text) => {
                <label for=(json_id.as_str())>(side.label()) " " <span class="muted">"JSON"</span></label>
                <textarea id=(json_id.as_str()) name=(side.json_box()) rows="4" data-test=(json_id.as_str()) aria-invalid=(json_error.is_some())>(text)</textarea>
                if let Some(error) = json_error {
                    <p class="field-error" data-test="field-error">(error)</p>
                }
            },
            Controls::Fields(fields) => {
                for field in fields {
                    let error = errors.of(&field.name).map(|error| error.to_string());
                    control(side: side, field: field, error: error, zone: zone)
                }
            },
        }
    })
}

#[component]
async fn control(cx: &Cx, side: Side, field: Field, error: Option<String>, zone: Tz) -> topcoat::Result<impl View> {
    let id = format!("{}-{}", side.hook(), field.name);
    let name = format!("{}{}", side.prefix(), field.name);
    let words = field.type_words();
    let invalid = error.is_some();
    let text = match &field.current {
        Current::Text(text) if field.kind == Kind::DateTime => local_date_time(text, zone),
        Current::Text(text) => text.clone(),
        Current::Picked(_) | Current::Unset => String::new(),
    };
    let picked = match &field.current {
        Current::Picked(values) => Some(values.clone()),
        Current::Text(_) | Current::Unset => None,
    };
    let hook = id.clone();
    Ok(view! {
        <label for=(id.as_str())>(field.name.as_str()) " " <span class="muted">(words)</span></label>
        match &field.kind {
            Kind::Boolean => {
                <input id=(id.as_str()) type="checkbox" name=(name.as_str()) value="true" checked=(text == "true") data-test=(hook.as_str())>
            },
            Kind::Choice(values) => {
                <select id=(id.as_str()) name=(name.as_str()) data-test=(hook.as_str()) aria-invalid=(invalid)>
                    if !field.required || text.is_empty() {
                        <option value="">"—"</option>
                    }
                    for value in values {
                        <option value=(value.as_str()) selected=(*value == text)>(value.as_str())</option>
                    }
                </select>
            },
            Kind::Choices(values) => {
                if picked.is_some() {
                    <input type="hidden" name=(name.as_str()) value="">
                }
                for value in values {
                    let checked = picked.as_ref().is_some_and(|picked| picked.contains(value));
                    <div>
                        <input type="checkbox" name=(name.as_str()) value=(value.as_str()) checked=(checked) data-test=(hook.as_str())>
                        (value.as_str())
                    </div>
                }
            },
            Kind::Json(_) => {
                <textarea id=(id.as_str()) name=(name.as_str()) rows="3" data-test=(hook.as_str()) aria-invalid=(invalid)>(text)</textarea>
            },
            kind => {
                let control = match kind {
                    Kind::Date => "date",
                    Kind::Time => "time",
                    Kind::DateTime => "datetime-local",
                    _ => "text",
                };
                <input
                    id=(id.as_str())
                    type=(control)
                    name=(name.as_str())
                    value=(text)
                    if matches!(kind, Kind::Time | Kind::DateTime) { step="1" }
                    data-test=(hook.as_str())
                    aria-invalid=(invalid)
                >
            },
        }
        if let Some(description) = &field.description {
            <p class="hint">(description.as_str())</p>
        }
        if let Some(error) = error {
            <p class="field-error" data-test="field-error">(error)</p>
        }
    })
}
