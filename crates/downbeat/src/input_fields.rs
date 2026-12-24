//! A start form from a task's input shape, and the input JSON back from the posted form. The shape
//! gives the fields, their order, descriptions and kinds.

#[cfg(any(feature = "console", test))]
use jiff::Timestamp;
#[cfg(any(feature = "console", test))]
use jiff::civil::{Date, DateTime};
#[cfg(any(feature = "console", test))]
use jiff::tz::AmbiguousOffset;
#[cfg(any(feature = "console", test))]
use serde_json::Map;
use serde_json::Value;

use crate::task::{FieldShape, FieldType, Shape};
#[cfg(any(feature = "console", test))]
use crate::zone::IanaZone;

/// One field of a start form.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field {
    /// The input's key, and the form control's `name`.
    pub(crate) name: String,
    /// The Rust type, shown beside the field.
    pub(crate) type_name: String,
    pub(crate) description: Option<String>,
    pub(crate) kind: Kind,
    /// False for an `Option`, which may be left unset (a form sends it as `null`), and for a field with a
    /// default.
    pub(crate) required: bool,
    /// Serde fills the field in when it is left out, so an unset one is not sent.
    pub(crate) has_default: bool,
    /// What the form shows now, from an earlier input or empty.
    pub(crate) current: Current,
}

/// How a field is edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A checkbox posting `true` when checked; for an `Option`, a choice of unset, yes or no.
    Boolean,
    Integer(IntegerRange),
    Number,
    /// `YYYY-MM-DD`.
    Date,
    /// `HH:MM` or `HH:MM:SS`.
    Time,
    /// RFC 3339, or `YYYY-MM-DDTHH:MM[:SS[.fraction]]` read in the definition's zone.
    DateTime,
    Text(TextKind),
    /// One of these values.
    Choice(Vec<String>),
    /// Any of these values: checkboxes sharing the field's name.
    Choices(Vec<String>),
    Json(JsonKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegerRange {
    Any,
    NotNegative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextKind {
    Plain,
    Id,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonKind {
    Any,
    List,
}

/// A field's value as the form shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Current {
    /// A text box's text, a choice's value, or `true`/`false` for a boolean: empty for an optional
    /// one that is unset.
    Text(String),
    /// The checked values of a `Choices` field. The page also posts a hidden empty pair under the
    /// field's name, so none checked reads back as `[]` rather than null.
    Picked(Vec<String>),
    /// A `Choices` field never set (null); the page posts no hidden pair for it.
    Unset,
}

/// A calendar date as `YYYY-MM-DD`.
#[cfg(any(feature = "console", test))]
pub(crate) fn parse_date(text: &str) -> Option<Date> {
    if text.len() != "YYYY-MM-DD".len()
        || !text
            .bytes()
            .enumerate()
            .all(|(at, byte)| if matches!(at, 4 | 7) { byte == b'-' } else { byte.is_ascii_digit() })
    {
        return None;
    }
    text.parse().ok()
}

/// A wall time as a `datetime-local` field writes it, `YYYY-MM-DDTHH:MM[:SS[.fraction]]`, in no
/// zone yet.
#[cfg(any(feature = "console", test))]
pub(crate) fn wall_time(text: &str) -> Option<DateTime> {
    DateTime::strptime("%Y-%m-%dT%H:%M", text).or_else(|_| DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", text)).ok()
}

/// A wall time skipped by a clock change in the console's zone, so it names no instant.
#[cfg(any(feature = "console", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("That time does not exist in the console's zone: the clocks skip it.")]
pub(crate) struct SkippedTime;

/// `wall` read in `zone`. A time the clocks repeat takes the earlier instant; one they skip is
/// refused.
#[cfg(any(feature = "console", test))]
pub(crate) fn wall_time_in_zone(wall: DateTime, zone: &IanaZone) -> Result<Timestamp, SkippedTime> {
    match zone.tz().to_ambiguous_timestamp(wall).offset() {
        AmbiguousOffset::Unambiguous { offset } | AmbiguousOffset::Fold { before: offset, .. } => {
            offset.to_timestamp(wall).map_err(|_| SkippedTime)
        }
        AmbiguousOffset::Gap { .. } => Err(SkippedTime),
    }
}

/// Why one field could not be read.
#[cfg(any(feature = "console", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FieldError {
    #[error("Required.")]
    Required,
    #[error("Choose one.")]
    ChooseOne,
    #[error("A whole number.")]
    WholeNumber,
    #[error("A whole number, 0 or more.")]
    NotNegative,
    #[error("A number.")]
    Number,
    #[error("A date as YYYY-MM-DD.")]
    Date,
    #[error("A time such as 2026-11-20T08:00:00Z.")]
    DateTime,
    #[error(transparent)]
    Skipped(#[from] SkippedTime),
    #[error("A time as HH:MM.")]
    Time,
    #[error("A UUID.")]
    Id,
    #[error("Not valid JSON.")]
    Json,
}

/// Each field that could not be read, in the form's order, by field name.
#[cfg(any(feature = "console", test))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FieldErrors(pub(crate) Vec<(String, FieldError)>);

#[cfg(any(feature = "console", test))]
impl FieldErrors {
    /// The error for this field, if it has one.
    pub(crate) fn of(&self, name: &str) -> Option<FieldError> {
        self.0.iter().find(|(field, _)| field == name).map(|(_, error)| *error)
    }
}

/// The error when the JSON box does not hold JSON: serde's message.
#[cfg(any(feature = "console", test))]
#[derive(Debug, thiserror::Error)]
#[error("not valid JSON")]
pub(crate) struct JsonBoxError(#[source] pub(crate) serde_json::Error);

impl Field {
    /// The field's type in plain words, such as "date, optional" or "one of 5".
    #[cfg(any(feature = "console", test))]
    pub(crate) fn type_words(&self) -> String {
        let words = self.kind_words();
        if self.required { words } else { format!("{words}, optional") }
    }

    /// The field's kind in plain words, such as "date" or "one of 5".
    pub(crate) fn kind_words(&self) -> String {
        match &self.kind {
            Kind::Boolean => "yes or no".to_owned(),
            Kind::Integer(IntegerRange::NotNegative) => "whole number, 0 or more".to_owned(),
            Kind::Integer(IntegerRange::Any) => "whole number".to_owned(),
            Kind::Number => "number".to_owned(),
            Kind::Date => "date".to_owned(),
            Kind::Time => "time".to_owned(),
            Kind::DateTime => "date and time".to_owned(),
            Kind::Text(TextKind::Id) => "ID".to_owned(),
            Kind::Text(TextKind::Plain) => "text".to_owned(),
            Kind::Choice(values) => format!("one of {}", values.len()),
            Kind::Choices(values) => format!("any of {}", values.len()),
            Kind::Json(JsonKind::List) => "JSON list".to_owned(),
            Kind::Json(JsonKind::Any) => "JSON".to_owned(),
        }
    }
}

/// The fields of the form, in the shape's order, filled from `earlier` when given; empty when the
/// shape has none (use the JSON box then). Stored inputs spell asymmetrically renamed fields by
/// their serialized `written_name()`, so that key is read before `field.name`.
pub(crate) fn fields(shape: &Shape, earlier: Option<&Value>) -> Vec<Field> {
    let earlier = earlier.and_then(Value::as_object);
    shape
        .fields
        .iter()
        .map(|field| {
            let value = earlier.and_then(|input| {
                let written = field.written_name();
                input.get(written).or_else(|| (written != field.name).then(|| input.get(&field.name)).flatten())
            });
            field_of(field, value)
        })
        .collect()
}

/// One field of the form, filled from `earlier` when given.
///
/// Unlike [`FieldShape::is_required`] (which governs whether a JSON object must contain the key),
/// `Field::required` tracks whether the form control needs a non-empty value: an `Option` with
/// `deserialize_with` and no default still sends `"field": null` when left blank in the form.
pub(crate) fn field_of(field: &FieldShape, earlier: Option<&Value>) -> Field {
    let (kind, required) = kind_of(field);
    let required = required && !field.has_default;
    let current = current_of(&kind, required, earlier);
    Field {
        name: field.name.clone(),
        type_name: field.type_name.clone(),
        description: field.description.clone(),
        kind,
        required,
        has_default: field.has_default,
        current,
    }
}

/// How a field is edited, and false when it may be left unset (an `Option`). Reads the canonical
/// [`FieldType`] shared with [`Shape::json_schema`], so the form and the API's schema always agree.
fn kind_of(field: &FieldShape) -> (Kind, bool) {
    match field.field_type() {
        // `Option<()>` is null either way, so it has nothing to leave unset.
        FieldType::Option(inner) if matches!(inner.as_ref(), FieldType::Unit) => (Kind::Json(JsonKind::Any), true),
        FieldType::Option(inner) => (kind_of_value(&inner), false),
        other => (kind_of_value(&other), true),
    }
}

/// How a non-`Option` [`FieldType`] is edited.
fn kind_of_value(ty: &FieldType) -> Kind {
    match ty {
        FieldType::Bool => Kind::Boolean,
        FieldType::Text | FieldType::Char => Kind::Text(TextKind::Plain),
        FieldType::Integer => Kind::Integer(IntegerRange::Any),
        FieldType::NotNegative => Kind::Integer(IntegerRange::NotNegative),
        FieldType::Number => Kind::Number,
        FieldType::Date => Kind::Date,
        FieldType::Time => Kind::Time,
        FieldType::DateTime => Kind::DateTime,
        FieldType::Uuid => Kind::Text(TextKind::Id),
        FieldType::Choice(values) => Kind::Choice(values.clone()),
        FieldType::List(item) => match item.as_ref() {
            FieldType::Choice(values) => Kind::Choices(values.clone()),
            _ => Kind::Json(JsonKind::List),
        },
        FieldType::Unit | FieldType::Option(_) | FieldType::Any => Kind::Json(JsonKind::Any),
    }
}

/// The form's value for a field, taken from an earlier input.
fn current_of(kind: &Kind, required: bool, value: Option<&Value>) -> Current {
    let value = value.filter(|value| !value.is_null());
    match (kind, value) {
        (Kind::Choices(_), None) => Current::Unset,
        // An earlier input from before the field was a list: one bare value.
        (Kind::Choices(_), Some(Value::String(one))) => Current::Picked(vec![one.clone()]),
        (Kind::Choices(_), Some(Value::Array(items))) => Current::Picked(
            items.iter().map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_owned)).collect(),
        ),
        (Kind::Boolean, None) if required => Current::Text("false".to_owned()),
        (_, None) => Current::Text(String::new()),
        (Kind::Json(_), Some(value)) | (_, Some(value @ (Value::Object(_) | Value::Array(_)))) => {
            Current::Text(value.to_string())
        }
        (_, Some(Value::String(text))) => Current::Text(text.clone()),
        (_, Some(value)) => Current::Text(value.to_string()),
    }
}

/// The input JSON from the posted form pairs, or an error per field that cannot be read. A field
/// with no pair reads as empty text; a `Choices` field takes every non-empty pair of its name. A
/// date and time without an offset is read in `zone`, the definition's.
#[cfg(any(feature = "console", test))]
pub(crate) fn input_from_form(
    fields: &[Field],
    pairs: &[(String, String)],
    zone: &IanaZone,
) -> Result<Value, FieldErrors> {
    let mut input = Map::new();
    let mut errors = Vec::new();
    for field in fields {
        let mut posted = pairs.iter().filter(|(name, _)| *name == field.name).map(|(_, value)| value.as_str());
        let read = match &field.kind {
            Kind::Choices(values) => Ok(picked(values, field.required, posted)),
            kind => read_text(kind, field.required, posted.next().unwrap_or_default(), zone),
        };
        match read {
            Ok(Value::Null) if field.has_default => {}
            Ok(value) => {
                input.insert(field.name.clone(), value);
            }
            Err(error) => errors.push((field.name.clone(), error)),
        }
    }
    if errors.is_empty() { Ok(Value::Object(input)) } else { Err(FieldErrors(errors)) }
}

/// The checked values, listed ones first in their order, then any earlier value no longer listed.
/// No pair at all is a list never set: null for an `Option`, `[]` otherwise.
#[cfg(any(feature = "console", test))]
fn picked<'a>(values: &[String], required: bool, posted: impl Iterator<Item = &'a str>) -> Value {
    let posted: Vec<&str> = posted.collect();
    if posted.is_empty() && !required {
        return Value::Null;
    }
    let mut checked: Vec<&str> = Vec::new();
    for value in posted.into_iter().filter(|value| !value.is_empty()) {
        if !checked.contains(&value) {
            checked.push(value);
        }
    }
    let listed = values.iter().map(String::as_str).filter(|value| checked.contains(value));
    let unlisted = checked.iter().copied().filter(|value| !values.iter().any(|listed| listed == value));
    Value::Array(listed.chain(unlisted).map(Value::from).collect())
}

#[cfg(any(feature = "console", test))]
fn read_text(kind: &Kind, required: bool, raw: &str, zone: &IanaZone) -> Result<Value, FieldError> {
    let text = raw.trim();
    // A required yes or no is a checkbox, which posts nothing when unchecked.
    if text.is_empty() && (*kind != Kind::Boolean || !required) {
        return match kind {
            _ if !required => Ok(Value::Null),
            Kind::Text(TextKind::Plain) => Ok(Value::from("")),
            Kind::Choice(_) => Err(FieldError::ChooseOne),
            _ => Err(FieldError::Required),
        };
    }
    match kind {
        Kind::Boolean => Ok(Value::Bool(text == "true")),
        Kind::Integer(range) => {
            let (digits, error) = match range {
                IntegerRange::Any => (text.strip_prefix('-').unwrap_or(text), FieldError::WholeNumber),
                IntegerRange::NotNegative => (text, FieldError::NotNegative),
            };
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(error);
            }
            match range {
                IntegerRange::Any => text
                    .parse::<i64>()
                    .map(Value::from)
                    .or_else(|_| text.parse::<u64>().map(Value::from))
                    .map_err(|_| FieldError::WholeNumber),
                IntegerRange::NotNegative => text.parse::<u64>().map(Value::from).map_err(|_| FieldError::NotNegative),
            }
        }
        Kind::Number => text
            .parse::<i64>()
            .map(Value::from)
            .ok()
            .or_else(|| text.parse::<f64>().ok().filter(|number| number.is_finite()).map(Value::from))
            .ok_or(FieldError::Number),
        Kind::Date => parse_date(text).map(|_| Value::from(text)).ok_or(FieldError::Date),
        Kind::DateTime => {
            let time = match text.parse::<Timestamp>() {
                Ok(time) => time,
                Err(_) => wall_time_in_zone(wall_time(text).ok_or(FieldError::DateTime)?, zone)?,
            };
            Ok(Value::from(time.to_string()))
        }
        Kind::Time => parse_time(text).ok_or(FieldError::Time),
        Kind::Text(TextKind::Plain) => Ok(Value::from(raw)),
        Kind::Text(TextKind::Id) => uuid::Uuid::parse_str(text).map(|_| Value::from(text)).map_err(|_| FieldError::Id),
        Kind::Choice(_) => Ok(Value::from(text)),
        Kind::Json(_) => serde_json::from_str(text).map_err(|_| FieldError::Json),
        Kind::Choices(_) => unreachable!("read by `picked`"),
    }
}

/// A date and time from an earlier input, as a `datetime-local` control shows it: the wall time
/// in `zone`, with any fraction of a second, which [`input_from_form`] reads back as the same
/// instant. Other text is kept.
#[cfg(any(feature = "console", test))]
pub(crate) fn local_date_time(text: &str, zone: &IanaZone) -> String {
    text.parse::<Timestamp>()
        .map_or_else(|_| text.to_owned(), |time| zone.local(time).strftime("%Y-%m-%dT%H:%M:%S%.f").to_string())
}

/// Shows the posted `pairs` in `fields` again, as the person wrote them, such as after an error.
#[cfg(any(feature = "console", test))]
pub(crate) fn refill(fields: &mut [Field], pairs: &[(String, String)]) {
    for field in fields {
        let mut posted = pairs.iter().filter(|(name, _)| *name == field.name).map(|(_, value)| value.as_str());
        field.current = match &field.kind {
            Kind::Choices(_) => {
                let picked: Vec<&str> = posted.collect();
                if picked.is_empty() {
                    Current::Unset
                } else {
                    Current::Picked(picked.into_iter().filter(|value| !value.is_empty()).map(str::to_owned).collect())
                }
            }
            Kind::Boolean if field.required => Current::Text((posted.next() == Some("true")).to_string()),
            _ => Current::Text(posted.next().unwrap_or_default().to_owned()),
        };
    }
}

/// `HH:MM`, `HH:MM:SS`, or `HH:MM:SS.fraction` checked as a real wall clock time.
#[cfg(any(feature = "console", test))]
fn parse_time(text: &str) -> Option<Value> {
    if text.len() == 5 && is_clock(text) {
        jiff::civil::Time::strptime("%H:%M", text).ok()?;
        return Some(Value::from(format!("{text}:00")));
    }
    if text.len() == 8 && is_clock(text) {
        jiff::civil::Time::strptime("%H:%M:%S", text).ok()?;
        return Some(Value::from(text));
    }
    if text.len() > 9
        && text.as_bytes()[8] == b'.'
        && is_clock(&text[..8])
        && text[9..].bytes().all(|byte| byte.is_ascii_digit())
    {
        jiff::civil::Time::strptime("%H:%M:%S%.f", text).ok()?;
        return Some(Value::from(text));
    }
    None
}

/// `NN:NN` or `NN:NN:NN`.
#[cfg(any(feature = "console", test))]
fn is_clock(text: &str) -> bool {
    text.bytes().enumerate().all(|(at, byte)| if at % 3 == 2 { byte == b':' } else { byte.is_ascii_digit() })
}

/// Parses the JSON box used when the shape has no fields; an empty box is null.
#[cfg(any(feature = "console", test))]
pub(crate) fn input_from_json_box(text: &str) -> Result<Value, JsonBoxError> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(JsonBoxError)
}

#[cfg(test)]
mod tests;
