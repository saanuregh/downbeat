//! `TaskData`: the values a task takes, and the form and comparison an output can have.
//!
//! A task's input is stored as JSON, published to callers as a shape, and compared to decide
//! whether two requests are the same work, so it implements `TaskData`. An output is any serde
//! type; one that implements `TaskData` gets its form fields in the console, and `.when_changed()`
//! leaves out its `not_compared` fields. `#[derive(TaskData)]` implements this trait for a struct;
//! fields marked `#[task_data(not_compared)]` are left out of the comparison.

use std::marker::PhantomData;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::Task;
use super::shape::Shape;

/// A value a task takes as input, or returns as an output with a form and fields to compare. Hold a set in
/// a `BTreeSet`: a `HashSet` is written in another order each time, so equal values compare as different.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a task's input",
    label = "not a task input",
    note = "add `#[derive(Serialize, Deserialize, TaskData)]` to `{Self}`, or wrap a type from another crate as `Json<…>`"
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
/// type from another crate that cannot derive `TaskData` due to Rust's orphan rule. A task's input
/// needs it for such a type; an output does not, though it may still use it.
///
/// The wrapped value serializes transparently (identical JSON to `T`), and its [`Shape`] names
/// `T` without listing fields (so the console edits it as JSON).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Json<T>(pub T);

impl<T> Json<T> {
    /// Wraps `value` so it can be used as a task's input.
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
        Shape::named(&serde_type_name::<T>())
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

/// A struct's identity from its serialized value, for `#[derive(TaskData)]`: without the fields
/// marked `#[task_data(not_compared)]`, named in `not_compared`, and with each field in `nested`
/// replaced by its own identity, so a `not_compared` field of a struct it holds is left out too. A
/// field serde did not write, such as one it skips when empty, stays out.
#[doc(hidden)]
pub fn compared_identity(mut value: Value, not_compared: &[&str], nested: Vec<(&str, Option<Value>)>) -> Value {
    if let Value::Object(map) = &mut value {
        for field in not_compared {
            map.remove(*field);
        }
        for (field, identity) in nested {
            if let (Some(identity), Some(written)) = (identity, map.get_mut(field)) {
                *written = identity;
            }
        }
    }
    value
}

/// A struct's field as `#[derive(TaskData)]` sees it, which cannot tell whether the field's type
/// implements [`TaskData`]: [`NestedIdentity`] answers its identity when it does, and
/// [`PlainIdentity`] answers nothing otherwise. Called as `(&FieldIdentity(&field)).nested_identity()`,
/// method lookup tries the first before it borrows again for the second.
#[doc(hidden)]
#[derive(Debug)]
pub struct FieldIdentity<'a, T: ?Sized>(pub &'a T);

/// The identity of a field whose type implements [`TaskData`].
#[doc(hidden)]
pub trait NestedIdentity {
    /// The field's identity.
    fn nested_identity(&self) -> Option<Value>;
}

impl<T: TaskData> NestedIdentity for FieldIdentity<'_, T> {
    fn nested_identity(&self) -> Option<Value> {
        Some(self.0.identity())
    }
}

/// No identity of its own for a field of any other type: its serialized value stands.
#[doc(hidden)]
pub trait PlainIdentity {
    /// Nothing.
    fn nested_identity(&self) -> Option<Value>;
}

impl<T: ?Sized> PlainIdentity for &FieldIdentity<'_, T> {
    fn nested_identity(&self) -> Option<Value> {
        None
    }
}

/// The name of `T` with every path inside it shortened to its last segment, as an author writes
/// it: `Vec<InsertSummary>` for `alloc::vec::Vec<market::InsertSummary>`, and `()` for `()`.
pub(crate) fn serde_type_name<T: ?Sized>() -> String {
    let full = std::any::type_name::<T>();
    let mut name = String::with_capacity(full.len());
    let mut segment_start = 0;
    for (index, character) in full.char_indices() {
        if character.is_alphanumeric() || character == '_' || character == ':' {
            continue;
        }
        name.push_str(last_path_segment(&full[segment_start..index]));
        name.push(character);
        segment_start = index + character.len_utf8();
    }
    name.push_str(last_path_segment(&full[segment_start..]));
    name
}

fn last_path_segment(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// The shape of `J`'s output when its type does not implement [`TaskData`]: its name and no
/// field, so the console edits it as JSON. `Task::output_shape`'s default, and what `#[task]` falls
/// back to. Keyed by the task, so an output that is not serde fails once, at its `impl Task`.
#[doc(hidden)]
pub fn whole_shape<J: Task>() -> Shape {
    Shape::named(&serde_type_name::<J::Output>())
}

/// The identity of `J`'s output when its type does not implement [`TaskData`]: all of it.
/// `Task::output_identity`'s default, and what `#[task]` falls back to.
#[doc(hidden)]
pub fn whole_identity<J: Task>(output: &J::Output) -> Value {
    serde_json::to_value(output).unwrap_or(Value::Null)
}

/// An output type as `#[task]` sees it, which cannot tell whether the type implements
/// [`TaskData`]: [`DerivedOutput`] answers its shape and identity when it does, and
/// [`SerdeOutput`] answers nothing otherwise, so the generated code takes [`whole_shape`] and
/// [`whole_identity`]. Called as `(&OutputType::<T>::new()).output_shape()`, method lookup tries
/// the first before it borrows again for the second. Generic code cannot make the choice: behind a
/// type parameter only the second is seen.
#[doc(hidden)]
#[derive(Debug)]
pub struct OutputType<T>(PhantomData<fn() -> T>);

impl<T> OutputType<T> {
    /// The probe for `T`.
    #[must_use]
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for OutputType<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The shape and identity of an output whose type implements [`TaskData`].
#[doc(hidden)]
pub trait DerivedOutput<T> {
    /// The type's own shape.
    fn output_shape(&self) -> Option<Shape>;
    /// The value's identity, without its `not_compared` fields.
    fn output_identity(&self, output: &T) -> Option<Value>;
}

impl<T: TaskData> DerivedOutput<T> for OutputType<T> {
    fn output_shape(&self) -> Option<Shape> {
        Some(T::shape())
    }

    fn output_identity(&self, output: &T) -> Option<Value> {
        Some(output.identity())
    }
}

/// Nothing for an output of any other type. It has no bound, so an output that is not serde fails
/// with serde's own message rather than one about this trait.
#[doc(hidden)]
pub trait SerdeOutput<T> {
    /// Nothing.
    fn output_shape(&self) -> Option<Shape>;
    /// Nothing.
    fn output_identity(&self, output: &T) -> Option<Value>;
}

impl<T> SerdeOutput<T> for &OutputType<T> {
    fn output_shape(&self) -> Option<Shape> {
        None
    }

    fn output_identity(&self, _output: &T) -> Option<Value> {
        None
    }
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

    #[test]
    fn a_type_name_shortens_every_path_inside_it() {
        assert_eq!(serde_type_name::<()>(), "()");
        assert_eq!(serde_type_name::<Vec<Option<String>>>(), "Vec<Option<String>>");
        assert_eq!(serde_type_name::<(u32, jiff::civil::Date)>(), "(u32, Date)");
        assert_eq!(serde_type_name::<std::collections::HashMap<String, [u8; 4]>>(), "HashMap<String, [u8; 4]>");
        assert_eq!(serde_type_name::<Json<Vec<Json<u8>>>>(), "Json<Vec<Json<u8>>>");
        assert_eq!(serde_type_name::<&'static str>(), "&str");
    }
}
