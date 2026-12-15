//! `TaskData`: the values that flow into and out of tasks.
//!
//! A task's input and output are stored as JSON, published to callers as a shape, and compared to
//! decide whether two requests are the same work. `#[derive(TaskData)]` implements this trait for a
//! struct; fields marked `#[task_data(not_compared)]` are left out of the comparison.

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// A value a task takes as input or returns as output.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a task's input or output",
    label = "not a task input or output",
    note = "add `#[derive(Serialize, Deserialize, TaskData)]` to `{Self}`"
)]
pub trait TaskData: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The part of the value that decides "the same work" and "unchanged". By default, all of it.
    /// Mark a field `#[task_data(not_compared)]` to leave it out; do not write this method by hand.
    #[doc(hidden)]
    fn identity(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// A description of the value's fields, published by the API so callers know what to send.
    fn shape() -> Shape;
}

/// The published description of a [`TaskData`] type.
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
pub struct FieldShape {
    /// The field's name as the JSON input spells it.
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
    /// server still checks every input against the real type.
    pub fn json_schema(&self) -> Value {
        let mut schema = if self.fields.is_empty() {
            schema_of(&self.type_name)
        } else {
            let properties: serde_json::Map<String, Value> =
                self.fields.iter().map(|field| (field.name.clone(), field.json_schema())).collect();
            let required: Vec<&str> = self
                .fields
                .iter()
                .filter(|field| generic_inner(&field.type_name.replace(' ', ""), "Option").is_none())
                .map(|field| field.name.as_str())
                .collect();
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
        }
    }

    /// Used by `#[derive(TaskData)]` to construct a field shape with all its metadata.
    #[doc(hidden)]
    pub fn __new(
        name: String,
        type_name: String,
        compared: bool,
        values: Vec<String>,
        list: bool,
        description: Option<String>,
    ) -> Self {
        FieldShape { name, type_name, compared, values, list, description }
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
/// names the same way (`console/forms/input.rs`).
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

macro_rules! plain_task_data {
    ($($ty:ty),* $(,)?) => {$(
        impl TaskData for $ty {
            fn shape() -> Shape {
                Shape::named(stringify!($ty))
            }
        }
    )*};
}

/// Wrapper that implements [`TaskData`] for any `Serialize + DeserializeOwned` type, such as a
/// type from another crate that cannot derive `TaskData` due to Rust's orphan rule.
///
/// The wrapped value serializes transparently (identical JSON to `T`), and its [`Shape`] names
/// `T` without listing fields (so the console edits it as JSON).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Json<T>(pub T);

impl<T> Json<T> {
    /// Wraps `value` so it can be used as a task's input or output.
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// Unwraps the inner value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> std::ops::Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> AsRef<T> for Json<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T> AsMut<T> for Json<T> {
    fn as_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Serialize + DeserializeOwned + Send + Sync + 'static> TaskData for Json<T> {
    fn shape() -> Shape {
        let full = std::any::type_name::<T>();
        let short = full.split('<').next().and_then(|head| head.rsplit("::").next()).unwrap_or(full);
        Shape::named(short)
    }
}

plain_task_data!(
    (),
    bool,
    char,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    f32,
    f64,
    String,
    jiff::civil::Date,
    jiff::civil::Time,
    jiff::Timestamp,
    uuid::Uuid,
    Value,
);

impl<T: TaskData> TaskData for Option<T> {
    fn identity(&self) -> Value {
        self.as_ref().map_or(Value::Null, TaskData::identity)
    }
    fn shape() -> Shape {
        Shape::named(&format!("Option<{}>", T::shape().type_name))
    }
}

impl<T: TaskData> TaskData for Vec<T> {
    fn identity(&self) -> Value {
        Value::Array(self.iter().map(TaskData::identity).collect())
    }
    fn shape() -> Shape {
        Shape::named(&format!("Vec<{}>", T::shape().type_name))
    }
}

macro_rules! tuple_task_data {
    ($($name:ident: $index:tt),+) => {
        impl<$($name: TaskData),+> TaskData for ($($name,)+) {
            fn identity(&self) -> Value {
                Value::Array(vec![$(self.$index.identity()),+])
            }
            fn shape() -> Shape {
                let parts: Vec<String> = vec![$($name::shape().type_name),+];
                Shape::named(&format!("({})", parts.join(", ")))
            }
        }
    };
}

tuple_task_data!(A: 0, B: 1);
tuple_task_data!(A: 0, B: 1, C: 2);
tuple_task_data!(A: 0, B: 1, C: 2, D: 3);

/// The hash that identifies a value's work: SHA-256 of its identity as canonical JSON.
///
/// Canonical means object keys sorted and null fields left out, so adding an optional field to a
/// type does not change the hash of values stored before it existed.
pub(crate) fn identity_hash(identity: &Value) -> String {
    let mut canonical = String::new();
    write_canonical(identity, &mut canonical);
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.iter().filter(|(_, v)| !v.is_null()).map(|(k, _)| k).collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// Removes the named top-level fields from a serialized struct; used by `#[derive(TaskData)]`.
#[doc(hidden)]
pub fn without_fields(mut value: Value, fields: &[&str]) -> Value {
    if let Value::Object(map) = &mut value {
        for field in fields {
            map.remove(*field);
        }
    }
    value
}

/// Decodes a value sent by a caller into `T`, refusing any field the type does not know, at any
/// depth, named by its dotted path such as `orders.0.typo`.
///
/// The type's own decoder decides what it knows, so a field it reads but leaves out when it writes
/// itself is still known. A field sent as `null` is not refused. Stored values are decoded
/// leniently instead, so old and new builds can run side by side.
pub(crate) fn decode_strict<T: DeserializeOwned>(sent: &Value) -> Result<T, String> {
    let mut ignored = Vec::new();
    let typed = serde_ignored::deserialize(sent.clone(), |path| ignored.push(segments(&path)))
        .map_err(|error| error.to_string())?;
    let unknown: Vec<String> =
        ignored.into_iter().filter(|path| !is_null_at(sent, path)).map(|path| path.join(".")).collect();
    if unknown.is_empty() { Ok(typed) } else { Err(format!("unknown field(s): {}", unknown.join(", "))) }
}

/// A path as the keys and indexes a caller would write; options and newtypes add none.
fn segments(path: &serde_ignored::Path<'_>) -> Vec<String> {
    use serde_ignored::Path;
    match path {
        Path::Root => Vec::new(),
        Path::Seq { parent, index } => [segments(parent), vec![index.to_string()]].concat(),
        Path::Map { parent, key } => [segments(parent), vec![key.clone()]].concat(),
        Path::Some { parent } | Path::NewtypeStruct { parent } | Path::NewtypeVariant { parent } => segments(parent),
    }
}

fn is_null_at(value: &Value, path: &[String]) -> bool {
    let found = path.iter().try_fold(value, |value, segment| match value {
        Value::Object(map) => map.get(segment),
        Value::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    });
    found.is_some_and(Value::is_null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hash_ignores_key_order_and_null_fields() {
        let a = identity_hash(&json!({"day": "2026-11-20", "broker": 1}));
        let b = identity_hash(&json!({"broker": 1, "day": "2026-11-20", "note": null}));
        assert_eq!(a, b);
    }

    #[test]
    fn hash_differs_for_different_values() {
        assert_ne!(identity_hash(&json!({"broker": 1})), identity_hash(&json!({"broker": 2})));
    }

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

    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct Order {
        day: u32,
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        lines: Vec<Line>,
    }

    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct Line {
        sku: String,
    }

    #[test]
    fn strict_decoding_names_unknown_fields_at_any_depth() {
        let sent = json!({"day": 1, "typo": 2, "lines": [{"sku": "a"}, {"sku": "b", "qty": 3}]});
        let refused = decode_strict::<Order>(&sent).unwrap_err();
        assert_eq!(refused, "unknown field(s): lines.1.qty, typo");
    }

    #[test]
    fn strict_decoding_accepts_known_fields_a_type_skips_and_unknown_nulls() {
        let sent = json!({"day": 1, "tags": [], "note": null, "retired": null, "lines": []});
        assert!(decode_strict::<Order>(&sent).is_ok());
    }

    #[test]
    fn json_wrapper_serializes_transparently_and_names_the_inner_type() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Summary {
            rows: u64,
        }
        let wrapped = Json::new(Summary { rows: 42 });
        assert_eq!(wrapped.rows, 42);
        assert_eq!(serde_json::to_value(&wrapped).unwrap(), json!({ "rows": 42 }));
        assert_eq!(Json::<Summary>::shape().type_name, "Summary");
        assert!(Json::<Summary>::shape().fields.is_empty());
        assert_eq!(wrapped.into_inner(), Summary { rows: 42 });
    }
}
