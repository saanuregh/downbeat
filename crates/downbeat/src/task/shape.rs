//! [`Shape`]: how a task's input or output type is published, so a caller in another
//! language or a form knows what to send.

use serde::Serialize;
use serde_json::Value;

use super::field_kind::{FieldMeta, FieldType};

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
    /// Compile-time [`FieldType`] attached by `#[derive(TaskData)]`, when the field's type was
    /// inspectable; empty for hand-built or deserialized shapes (which fall back to
    /// [`FieldType::from_shape`]). Excluded from serialization and `PartialEq`.
    #[serde(skip)]
    pub(crate) kind: FieldKindCache,
}

/// Internal compile-time resolution cache on [`FieldShape`].
///
/// Always compares equal so derived shapes compare equal to hand-constructed (`FieldShape::new`)
/// and JSON-round-tripped shapes.
#[derive(Debug, Clone, Default, Eq)]
pub(crate) struct FieldKindCache(Option<ResolvedKind>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedKind {
    kind: FieldType,
    allows_missing: bool,
}

impl PartialEq for FieldKindCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl FieldKindCache {
    fn some(kind: FieldType, allows_missing: bool) -> Self {
        Self(Some(ResolvedKind { kind, allows_missing }))
    }

    fn kind(&self) -> Option<&FieldType> {
        self.0.as_ref().map(|resolved| &resolved.kind)
    }

    fn allows_missing(&self) -> Option<bool> {
        self.0.as_ref().map(|resolved| resolved.allows_missing)
    }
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
            FieldType::from_type_name(&self.type_name).json_schema()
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
            kind: FieldKindCache::default(),
        }
    }

    /// Used by `#[derive(TaskData)]` for an inspectable field whose [`FieldMeta`] was resolved via
    /// [`super::FieldProbe`].
    #[doc(hidden)]
    pub fn __from_meta(
        name: String,
        written_name: String,
        written_type: &str,
        meta: FieldMeta,
        compared: bool,
        description: Option<String>,
        has_default: bool,
    ) -> Self {
        let written_name = (written_name != name).then_some(written_name);
        let type_name = meta.canonical_type_name.unwrap_or_else(|| written_type.to_owned());
        let (values, list) = meta.kind.published_choices();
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
            kind: FieldKindCache::some(meta.kind, meta.allows_missing),
        }
    }

    /// Used by `#[derive(TaskData)]` for a field whose Rust type cannot be inspected directly
    /// (generic parameter, non-`'static` lifetime, custom serde function, or converted struct).
    #[doc(hidden)]
    pub fn __uninspected(
        name: String,
        written_name: String,
        type_name: String,
        compared: bool,
        description: Option<String>,
        has_default: bool,
    ) -> Self {
        let written_name = (written_name != name).then_some(written_name);
        FieldShape {
            name,
            type_name,
            compared,
            values: Vec::new(),
            list: false,
            description,
            has_default,
            written_name,
            read_by_function: false,
            not_written: false,
            kind: FieldKindCache::default(),
        }
    }

    /// Used by `#[derive(TaskData)]` for a field serde reads with the type's own function.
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

    /// The canonical [`FieldType`] of this field: compile-time resolved when attached, or parsed
    /// from its published `type_name`/`values`/`list` otherwise.
    pub(crate) fn field_type(&self) -> FieldType {
        self.kind.kind().cloned().unwrap_or_else(|| FieldType::from_shape(&self.type_name, &self.values, self.list))
    }

    /// Whether a JSON input without the field key is refused.
    pub(crate) fn is_required(&self) -> bool {
        let allows_missing = self.kind.allows_missing().unwrap_or_else(|| self.field_type().is_option());
        !self.has_default && (self.read_by_function || !allows_missing)
    }

    /// The field's name as its type writes it, which is how a run's stored input spells it.
    pub(crate) fn written_name(&self) -> &str {
        self.written_name.as_deref().unwrap_or(&self.name)
    }

    /// The field's JSON Schema, with its description attached.
    fn json_schema(&self) -> Value {
        let mut schema = self.field_type().json_schema();
        if let (Some(description), Value::Object(map)) = (&self.description, &mut schema) {
            map.insert("description".to_owned(), Value::String(description.clone()));
        }
        schema
    }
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
        let schema_of = |name: &str| FieldType::from_type_name(name).json_schema();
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
        assert_eq!(
            schema_of("std::option::Option<std::vec::Vec<u32>>"),
            json!({ "anyOf": [{ "type": "array", "items": { "type": "integer", "minimum": 0 } }, { "type": "null" }] })
        );
        assert_eq!(schema_of("Lopsided"), json!({}), "a type it does not know takes any value");
        assert_eq!(schema_of("Date"), json!({}), "bare Date could be a user struct");
        assert_eq!(schema_of("Time"), json!({}), "bare Time could be a user struct");
        assert_eq!(schema_of("Timestamp"), json!({}), "bare Timestamp could be a user struct");
        assert_eq!(schema_of("jiff::civil::Date"), json!({ "type": "string", "format": "date" }));
        assert_eq!(schema_of("jiff::civil::Time"), json!({ "type": "string", "format": "time" }));
        assert_eq!(schema_of("jiff::Timestamp"), json!({ "type": "string", "format": "date-time" }));
    }
}
