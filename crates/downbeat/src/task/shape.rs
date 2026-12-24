//! [`Shape`]: how a task's input or output type is published, so a caller in another
//! language or a form knows what to send, and how its type names read as plain types.

use serde::Serialize;
use serde_json::Value;

/// The published description of a task's input or output type: its fields when the type derives
/// [`TaskData`](super::TaskData), its name alone otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct Shape {
    /// The Rust type, as written.
    pub type_name: String,
    /// For a struct, its fields; empty for anything else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldShape>,
}

/// One field of a struct's [`Shape`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[non_exhaustive]
#[expect(clippy::struct_excessive_bools, reason = "independent facts about a field")]
pub struct FieldShape {
    /// The field's name as the JSON input spells it, the name serde reads.
    pub name: String,
    /// The field's Rust type, as written.
    pub type_name: String,
    /// False for a field marked `#[task_data(not_compared)]`.
    pub compared: bool,
    /// The values a person can pick, when the field is an enum of unit variants, an `Option` of
    /// one, or (with `list`) a list of one: the names serde writes, in order. Empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// True for a list (a `Vec` or a set, also inside an `Option`) whose items each take one of
    /// `values`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list: bool,
    /// The field's doc comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// True when serde fills the field in when it is left out, as `#[serde(default)]` on the field
    /// or on its struct says, so a caller may leave it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_default: bool,
    /// The name serde writes, when it is not `name`: a run's stored input spells the field so.
    #[serde(skip)]
    pub(crate) written_name: Option<String>,
    /// Serde reads it with the type's own function, and so refuses an input without it, `Option` or not.
    #[serde(skip)]
    pub(crate) read_by_function: bool,
    /// Serde never writes this field as an object key in the stored JSON (`skip_serializing`,
    /// container `transparent`, or container `into`), so `one_at_a_time_per` cannot read it.
    #[serde(skip)]
    pub(crate) not_written: bool,
}

impl Shape {
    /// The shape of a value with no fields of its own, such as a number or a date.
    pub fn named(type_name: &str) -> Self {
        Shape { type_name: type_name.to_owned(), fields: Vec::new() }
    }

    /// The shape of a struct with these fields.
    pub fn with_fields(type_name: impl Into<String>, fields: Vec<FieldShape>) -> Self {
        Shape { type_name: type_name.into(), fields }
    }

    /// A JSON Schema (draft 2020-12) of the value, for a caller in another language or a form.
    /// Types it does not recognise, such as a product's own newtypes, accept any value; the
    /// server still checks every input against the real type. Every field is required but one with a
    /// default and an `Option` that serde reads itself, not through `deserialize_with` or `with`.
    pub fn json_schema(&self) -> Value {
        let mut schema = if self.fields.is_empty() {
            schema_of(&self.type_name)
        } else {
            let properties: serde_json::Map<String, Value> =
                self.fields.iter().map(|field| (field.name.clone(), field.json_schema())).collect();
            let required: Vec<&str> =
                self.fields.iter().filter(|field| field.is_required()).map(|field| field.name.as_str()).collect();
            serde_json::json!({ "type": "object", "properties": properties, "required": required })
        };
        if let Value::Object(map) = &mut schema {
            map.insert("title".to_owned(), Value::String(self.type_name.clone()));
        }
        schema
    }
}

impl FieldShape {
    /// A compared field with this JSON name and Rust type name, and no enum choices or description.
    pub fn new(name: impl Into<String>, type_name: impl Into<String>) -> Self {
        FieldShape {
            name: name.into(),
            type_name: type_name.into(),
            compared: true,
            values: Vec::new(),
            list: false,
            description: None,
            has_default: false,
            written_name: None,
            read_by_function: false,
            not_written: false,
        }
    }

    /// Used by `#[derive(TaskData)]` to construct a field shape with all its metadata. `written_name`
    /// is the name serde writes, which may differ from `name`, the one it reads.
    #[doc(hidden)]
    #[expect(clippy::too_many_arguments, reason = "called only by the derive")]
    pub fn __new(
        name: String,
        written_name: String,
        type_name: String,
        compared: bool,
        values: Vec<String>,
        list: bool,
        description: Option<String>,
        has_default: bool,
    ) -> Self {
        let written_name = (written_name != name).then_some(written_name);
        FieldShape {
            name,
            type_name,
            compared,
            values,
            list,
            description,
            has_default,
            written_name,
            read_by_function: false,
            not_written: false,
        }
    }

    /// Used by `#[derive(TaskData)]` for a field serde reads with the type's own function. Apart from
    /// `__new`, so a type without such a field still compiles with newer macros and an older `downbeat`.
    #[doc(hidden)]
    #[must_use]
    pub fn __read_by_function(self) -> Self {
        FieldShape { read_by_function: true, ..self }
    }

    /// Used by `#[derive(TaskData)]` for a field serde does not write as an object key (skipped on
    /// serialization, or inside a `#[serde(transparent)]` / `#[serde(into)]` struct).
    #[doc(hidden)]
    #[must_use]
    pub fn __not_written(self) -> Self {
        FieldShape { not_written: true, ..self }
    }

    /// Whether an input without the field is refused.
    pub(crate) fn is_required(&self) -> bool {
        let is_option = generic_inner(&self.type_name.replace(' ', ""), "Option").is_some();
        !self.has_default && (self.read_by_function || !is_option)
    }

    /// The field's name as its type writes it, which is how a run's stored input spells it.
    pub(crate) fn written_name(&self) -> &str {
        self.written_name.as_deref().unwrap_or(&self.name)
    }

    /// The field's JSON Schema: its type's, narrowed to its values, with its description.
    fn json_schema(&self) -> Value {
        let mut schema = if self.values.is_empty() {
            schema_of(&self.type_name)
        } else {
            let item = serde_json::json!({ "type": "string", "enum": self.values });
            let picked = if self.list { serde_json::json!({ "type": "array", "items": item }) } else { item };
            let written = self.type_name.replace(' ', "");
            let outer = written.split('<').next().unwrap_or_default();
            if outer.rsplit("::").next() == Some("Option") {
                serde_json::json!({ "anyOf": [picked, { "type": "null" }] })
            } else {
                picked
            }
        };
        if let (Some(description), Value::Object(map)) = (&self.description, &mut schema) {
            map.insert("description".to_owned(), Value::String(description.clone()));
        }
        schema
    }
}

/// Extracts the inner type of `Option<T>`, `std::option::Option<T>`, `Vec<T>`, `std::vec::Vec<T>`,
/// etc. from a whitespace-stripped Rust type name.
fn generic_inner<'a>(name: &'a str, wrapper: &str) -> Option<&'a str> {
    let (outer, rest) = name.split_once('<')?;
    let inner = rest.strip_suffix('>')?;
    (outer.rsplit("::").next() == Some(wrapper)).then_some(inner)
}

/// The JSON Schema of a Rust type, written as `type_name` gives it. The console's forms read type
/// names the same way (`crate::input_fields`).
fn schema_of(type_name: &str) -> Value {
    use serde_json::json;
    let name = type_name.replace(' ', "");
    if let Some(inner) = generic_inner(&name, "Option") {
        return json!({ "anyOf": [schema_of(inner), { "type": "null" }] });
    }
    if let Some(inner) = generic_inner(&name, "Vec") {
        return json!({ "type": "array", "items": schema_of(inner) });
    }
    match ScalarType::of(&name) {
        Some(ScalarType::Unit) => json!({ "type": "null" }),
        Some(ScalarType::Bool) => json!({ "type": "boolean" }),
        Some(ScalarType::Text) => json!({ "type": "string" }),
        Some(ScalarType::Char) => json!({ "type": "string", "minLength": 1, "maxLength": 1 }),
        Some(ScalarType::Integer) => json!({ "type": "integer" }),
        Some(ScalarType::NotNegative) => json!({ "type": "integer", "minimum": 0 }),
        Some(ScalarType::Number) => json!({ "type": "number" }),
        Some(ScalarType::Date) => json!({ "type": "string", "format": "date" }),
        Some(ScalarType::Time) => json!({ "type": "string", "format": "time" }),
        Some(ScalarType::Uuid) => json!({ "type": "string", "format": "uuid" }),
        Some(ScalarType::DateTime) => json!({ "type": "string", "format": "date-time" }),
        None => json!({}),
    }
}

/// A plain type a field's type name stands for, read from its last path segment, so the API's
/// schema and the console's forms read a type name the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScalarType {
    Unit,
    Bool,
    Text,
    Char,
    Integer,
    NotNegative,
    Number,
    Date,
    Time,
    Uuid,
    DateTime,
}

impl ScalarType {
    /// The plain type `name`, written without spaces, stands for; `None` for any other type.
    pub(crate) fn of(name: &str) -> Option<ScalarType> {
        // Jiff's short names (`Date`, `Time`, `Timestamp`) can collide with product structs, so
        // match only qualified Jiff paths (which `field_type_name` emits for real Jiff fields).
        match name {
            "jiff::civil::Date" | "downbeat::jiff::civil::Date" => return Some(ScalarType::Date),
            "jiff::civil::Time" | "downbeat::jiff::civil::Time" => return Some(ScalarType::Time),
            "jiff::Timestamp" | "downbeat::jiff::Timestamp" => return Some(ScalarType::DateTime),
            _ => {}
        }
        let last = name.rsplit("::").next().unwrap_or(name);
        Some(match last {
            "()" => ScalarType::Unit,
            "bool" => ScalarType::Bool,
            "String" | "str" | "&str" => ScalarType::Text,
            "char" => ScalarType::Char,
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" => ScalarType::Integer,
            "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => ScalarType::NotNegative,
            "f32" | "f64" => ScalarType::Number,
            "Uuid" => ScalarType::Uuid,
            _ => return None,
        })
    }
}

/// Canonicalizes the `FieldShape.type_name` of a struct field when its actual Rust type is one of
/// the three Jiff scalar types (or an `Option`/`Vec` wrapper around one), so `Date`/`Time`/
/// `Timestamp` imported via `prelude` or type aliases are recognised while unrelated user types of
/// the same short name are not.
#[doc(hidden)]
pub fn field_type_name<T: 'static>(written: &str) -> String {
    use jiff::Timestamp;
    use jiff::civil::{Date, Time};
    use std::any::TypeId;

    macro_rules! jiff_names {
        ($($ty:ty => $name:literal),* $(,)?) => {
            [
                $((TypeId::of::<$ty>(), $name),)*
                $((TypeId::of::<Option<$ty>>(), concat!("Option<", $name, ">")),)*
                $((TypeId::of::<Vec<$ty>>(), concat!("Vec<", $name, ">")),)*
                $((TypeId::of::<Option<Vec<$ty>>>(), concat!("Option<Vec<", $name, ">>")),)*
                $((TypeId::of::<Vec<Option<$ty>>>(), concat!("Vec<Option<", $name, ">>")),)*
            ]
        };
    }

    let id = TypeId::of::<T>();
    let known = jiff_names!(
        Date => "jiff::civil::Date",
        Time => "jiff::civil::Time",
        Timestamp => "jiff::Timestamp",
    );
    known.into_iter().find_map(|(known_id, name)| (known_id == id).then_some(name)).unwrap_or(written).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn describes_a_struct_as_a_json_schema() {
        let shape = Shape {
            type_name: "Report".into(),
            fields: vec![
                FieldShape {
                    name: "day".into(),
                    type_name: "jiff::civil::Date".into(),
                    compared: true,
                    ..FieldShape::default()
                },
                FieldShape {
                    name: "note".into(),
                    type_name: "Option<String>".into(),
                    compared: false,
                    ..FieldShape::default()
                },
                FieldShape {
                    name: "ids".into(),
                    type_name: "Vec<u32>".into(),
                    compared: true,
                    ..FieldShape::default()
                },
            ],
        };
        assert_eq!(
            shape.json_schema(),
            json!({
                "title": "Report",
                "type": "object",
                "properties": {
                    "day": { "type": "string", "format": "date" },
                    "note": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                    "ids": { "type": "array", "items": { "type": "integer", "minimum": 0 } },
                },
                "required": ["day", "ids"],
            })
        );
        assert_eq!(Shape::named("()").json_schema(), json!({ "title": "()", "type": "null" }));
    }

    #[test]
    fn every_number_and_text_type_has_its_kind() {
        struct Date;
        struct Timestamp;

        for signed in ["i8", "i16", "i32", "i64", "i128", "isize"] {
            assert_eq!(schema_of(signed), json!({ "type": "integer" }), "{signed}");
        }
        for unsigned in ["u8", "u16", "u32", "u64", "u128", "usize"] {
            assert_eq!(schema_of(unsigned), json!({ "type": "integer", "minimum": 0 }), "{unsigned}");
        }
        assert_eq!(schema_of("char"), json!({ "type": "string", "minLength": 1, "maxLength": 1 }));
        for text in ["String", "str", "& str", "std::string::String"] {
            assert_eq!(schema_of(text), json!({ "type": "string" }), "{text}");
        }
        assert_eq!(
            schema_of("Option < u128 >"),
            json!({ "anyOf": [{ "type": "integer", "minimum": 0 }, { "type": "null" }] })
        );
        assert_eq!(schema_of("Lopsided"), json!({}), "a type it does not know takes any value");
        assert_eq!(schema_of("Date"), json!({}), "bare Date could be a user struct");
        assert_eq!(schema_of("Time"), json!({}), "bare Time could be a user struct");
        assert_eq!(schema_of("Timestamp"), json!({}), "bare Timestamp could be a user struct");
        assert_eq!(schema_of("jiff::civil::Date"), json!({ "type": "string", "format": "date" }));
        assert_eq!(schema_of("jiff::civil::Time"), json!({ "type": "string", "format": "time" }));
        assert_eq!(schema_of("jiff::Timestamp"), json!({ "type": "string", "format": "date-time" }));

        assert_eq!(field_type_name::<Date>("Date"), "Date");
        assert_eq!(field_type_name::<Timestamp>("Timestamp"), "Timestamp");
        assert_eq!(field_type_name::<jiff::civil::Date>("Date"), "jiff::civil::Date");
        assert_eq!(field_type_name::<Option<jiff::Timestamp>>("Option<Timestamp>"), "Option<jiff::Timestamp>");
        assert_eq!(field_type_name::<Vec<jiff::civil::Time>>("Vec<Time>"), "Vec<jiff::civil::Time>");
    }
}
