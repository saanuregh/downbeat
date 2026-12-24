//! Compile-time field type resolution for `#[derive(TaskData)]`.
//!
//! Types downbeat knows directly (primitives, `String`, `jiff` date/time types, `Uuid`, `Value`,
//! `Json`, standard `Option`/`Vec`/set wrappers around them, and every `#[derive(TaskData)]` struct
//! or unit enum) implement [`FieldKind`] and resolve purely at compile time — including behind type
//! aliases and fully qualified paths (`std::option::Option<u32>`).
//!
//! Only fields whose type is neither a [`FieldKind`] nor a standard wrapper around one (such as a
//! serde-only unit enum from another crate) fall back to [`super::choices::probe`].

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::Json;
use super::choices;

/// Canonical structure of a field's or value's type, shared by [`super::Shape::json_schema`],
/// [`crate::input_fields`], and [`crate::task_usage`] so all three always agree.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldType {
    Unit,
    Bool,
    Char,
    Text,
    Integer,
    NotNegative,
    Number,
    Date,
    Time,
    DateTime,
    Uuid,
    Choice(Vec<String>),
    Option(Box<FieldType>),
    List(Box<FieldType>),
    Any,
}

impl FieldType {
    /// Whether this type is an `Option<…>`.
    pub(crate) fn is_option(&self) -> bool {
        matches!(self, FieldType::Option(_))
    }

    /// The `(values, list)` pair published in [`super::FieldShape`] JSON for unit-enum choices
    /// (including inside an `Option`, a list, or an `Option` of a list).
    pub(crate) fn published_choices(&self) -> (Vec<String>, bool) {
        let inner = match self {
            FieldType::Option(inner) => inner.as_ref(),
            other => other,
        };
        match inner {
            FieldType::Choice(values) if !values.is_empty() => (values.clone(), false),
            FieldType::List(item) => match item.as_ref() {
                FieldType::Choice(values) if !values.is_empty() => (values.clone(), true),
                _ => (Vec::new(), false),
            },
            _ => (Vec::new(), false),
        }
    }

    /// A JSON Schema (draft 2020-12) fragment describing this type.
    pub(crate) fn json_schema(&self) -> Value {
        use serde_json::json;
        match self {
            FieldType::Unit => json!({ "type": "null" }),
            FieldType::Bool => json!({ "type": "boolean" }),
            FieldType::Text => json!({ "type": "string" }),
            FieldType::Char => json!({ "type": "string", "minLength": 1, "maxLength": 1 }),
            FieldType::Integer => json!({ "type": "integer" }),
            FieldType::NotNegative => json!({ "type": "integer", "minimum": 0 }),
            FieldType::Number => json!({ "type": "number" }),
            FieldType::Date => json!({ "type": "string", "format": "date" }),
            FieldType::Time => json!({ "type": "string", "format": "time" }),
            FieldType::Uuid => json!({ "type": "string", "format": "uuid" }),
            FieldType::DateTime => json!({ "type": "string", "format": "date-time" }),
            FieldType::Choice(values) => json!({ "type": "string", "enum": values }),
            FieldType::Option(inner) => json!({ "anyOf": [inner.json_schema(), { "type": "null" }] }),
            FieldType::List(item) => json!({ "type": "array", "items": item.json_schema() }),
            FieldType::Any => json!({}),
        }
    }

    /// Fallback parser for hand-built or JSON-deserialized [`super::FieldShape`] values whose
    /// compile-time [`FieldType`] is not attached.
    pub(crate) fn from_shape(type_name: &str, values: &[String], list: bool) -> FieldType {
        let name = type_name.replace(' ', "");
        if !values.is_empty() {
            let choice = FieldType::Choice(values.to_vec());
            let picked = if list { FieldType::List(Box::new(choice)) } else { choice };
            return if generic_inner(&name, "Option").is_some() { FieldType::Option(Box::new(picked)) } else { picked };
        }
        Self::from_stripped(&name)
    }

    /// Parses a standalone type name (without spaces) into a [`FieldType`].
    pub(crate) fn from_type_name(type_name: &str) -> FieldType {
        Self::from_stripped(&type_name.replace(' ', ""))
    }

    fn from_stripped(name: &str) -> FieldType {
        if let Some(inner) = generic_inner(name, "Option") {
            return FieldType::Option(Box::new(Self::from_stripped(inner)));
        }
        if let Some(inner) = generic_inner(name, "Vec")
            .or_else(|| generic_inner(name, "BTreeSet"))
            .or_else(|| generic_inner(name, "HashSet"))
            .or_else(|| generic_inner(name, "VecDeque"))
        {
            return FieldType::List(Box::new(Self::from_stripped(inner)));
        }
        // Jiff's short names (`Date`, `Time`, `Timestamp`) can collide with product structs, so
        // match only qualified Jiff paths here (derived fields resolve via `FieldKind` directly).
        match name {
            "jiff::civil::Date" | "downbeat::jiff::civil::Date" => return FieldType::Date,
            "jiff::civil::Time" | "downbeat::jiff::civil::Time" => return FieldType::Time,
            "jiff::Timestamp" | "downbeat::jiff::Timestamp" => return FieldType::DateTime,
            _ => {}
        }
        match name.rsplit("::").next().unwrap_or(name) {
            "()" => FieldType::Unit,
            "bool" => FieldType::Bool,
            "String" | "str" | "&str" => FieldType::Text,
            "char" => FieldType::Char,
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" => FieldType::Integer,
            "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => FieldType::NotNegative,
            "f32" | "f64" => FieldType::Number,
            "Uuid" => FieldType::Uuid,
            _ => FieldType::Any,
        }
    }
}

/// Extracts the inner type of `Option<T>`, `std::option::Option<T>`, `Vec<T>`, `std::vec::Vec<T>`,
/// etc. from a whitespace-stripped Rust type name.
fn generic_inner<'a>(name: &'a str, wrapper: &str) -> Option<&'a str> {
    let (outer, rest) = name.split_once('<')?;
    let inner = rest.strip_suffix('>')?;
    (outer.rsplit("::").next() == Some(wrapper)).then_some(inner)
}

/// Maximum recursion depth for [`FieldKind::field_meta`] across newtypes and collection wrappers,
/// preventing stack overflow on recursive `TaskData` types such as `struct Tree(Vec<Tree>)`.
#[doc(hidden)]
pub const MAX_FIELD_KIND_DEPTH: u8 = 8;

/// Compile-time field metadata produced by [`FieldProbe`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMeta {
    pub kind: FieldType,
    /// Canonical `type_name` override when the source spelling would be ambiguous in serialized
    /// [`super::Shape`] JSON (such as `Date` -> `"jiff::civil::Date"`), or `None` to keep the
    /// written Rust type spelling.
    pub canonical_type_name: Option<String>,
    /// True when serde allows omitting this field's key from a JSON object without
    /// `#[serde(default)]` (`Option<T>`, type aliases to it, and `#[serde(transparent)]` wrappers
    /// around one; false for non-transparent newtype structs like `struct OptId(Option<u64>)`).
    pub allows_missing: bool,
}

impl FieldMeta {
    /// Metadata for an opaque JSON value that does not accept missing keys.
    #[doc(hidden)]
    #[must_use]
    pub const fn any() -> Self {
        Self { kind: FieldType::Any, canonical_type_name: None, allows_missing: false }
    }

    /// Metadata for a known non-`Option` [`FieldType`] with no canonical `type_name` override.
    #[doc(hidden)]
    #[must_use]
    pub const fn of(kind: FieldType) -> Self {
        Self { kind, canonical_type_name: None, allows_missing: false }
    }
}

/// Compile-time type metadata for types downbeat recognizes natively and types deriving
/// [`super::TaskData`].
#[doc(hidden)]
pub trait FieldKind {
    fn field_meta(depth: u8) -> FieldMeta;
}

macro_rules! scalar_field_kind {
    ($($ty:ty => $kind:expr),* $(,)?) => {$(
        impl FieldKind for $ty {
            fn field_meta(_depth: u8) -> FieldMeta {
                FieldMeta::of($kind)
            }
        }
    )*};
}

scalar_field_kind!(
    () => FieldType::Unit,
    bool => FieldType::Bool,
    char => FieldType::Char,
    String => FieldType::Text,
    i8 => FieldType::Integer,
    i16 => FieldType::Integer,
    i32 => FieldType::Integer,
    i64 => FieldType::Integer,
    i128 => FieldType::Integer,
    isize => FieldType::Integer,
    u8 => FieldType::NotNegative,
    u16 => FieldType::NotNegative,
    u32 => FieldType::NotNegative,
    u64 => FieldType::NotNegative,
    u128 => FieldType::NotNegative,
    usize => FieldType::NotNegative,
    f32 => FieldType::Number,
    f64 => FieldType::Number,
    uuid::Uuid => FieldType::Uuid,
    Value => FieldType::Any,
);

impl FieldKind for jiff::civil::Date {
    fn field_meta(_depth: u8) -> FieldMeta {
        FieldMeta {
            kind: FieldType::Date,
            canonical_type_name: Some("jiff::civil::Date".to_owned()),
            allows_missing: false,
        }
    }
}

impl FieldKind for jiff::civil::Time {
    fn field_meta(_depth: u8) -> FieldMeta {
        FieldMeta {
            kind: FieldType::Time,
            canonical_type_name: Some("jiff::civil::Time".to_owned()),
            allows_missing: false,
        }
    }
}

impl FieldKind for jiff::Timestamp {
    fn field_meta(_depth: u8) -> FieldMeta {
        FieldMeta {
            kind: FieldType::DateTime,
            canonical_type_name: Some("jiff::Timestamp".to_owned()),
            allows_missing: false,
        }
    }
}

impl<T> FieldKind for Json<T> {
    fn field_meta(_depth: u8) -> FieldMeta {
        FieldMeta::any()
    }
}

impl<T: FieldKind> FieldKind for Option<T> {
    fn field_meta(depth: u8) -> FieldMeta {
        if depth >= MAX_FIELD_KIND_DEPTH {
            return FieldMeta::any();
        }
        let inner = T::field_meta(depth + 1);
        FieldMeta {
            kind: FieldType::Option(Box::new(inner.kind)),
            canonical_type_name: inner.canonical_type_name.map(|name| format!("Option<{name}>")),
            allows_missing: true,
        }
    }
}

fn list_field_meta<T: FieldKind>(wrapper: &str, depth: u8) -> FieldMeta {
    if depth >= MAX_FIELD_KIND_DEPTH {
        return FieldMeta::any();
    }
    let inner = T::field_meta(depth + 1);
    FieldMeta {
        kind: FieldType::List(Box::new(inner.kind)),
        canonical_type_name: inner.canonical_type_name.map(|name| format!("{wrapper}<{name}>")),
        allows_missing: false,
    }
}

impl<T: FieldKind> FieldKind for Vec<T> {
    fn field_meta(depth: u8) -> FieldMeta {
        list_field_meta::<T>("Vec", depth)
    }
}

impl<T: FieldKind> FieldKind for BTreeSet<T> {
    fn field_meta(depth: u8) -> FieldMeta {
        list_field_meta::<T>("BTreeSet", depth)
    }
}

impl<T: FieldKind, S> FieldKind for HashSet<T, S> {
    fn field_meta(depth: u8) -> FieldMeta {
        list_field_meta::<T>("HashSet", depth)
    }
}

impl<T: FieldKind> FieldKind for VecDeque<T> {
    fn field_meta(depth: u8) -> FieldMeta {
        list_field_meta::<T>("VecDeque", depth)
    }
}

macro_rules! tuple_field_kind {
    ($($name:ident),+) => {
        impl<$($name),+> FieldKind for ($($name,)+) {
            fn field_meta(_depth: u8) -> FieldMeta {
                FieldMeta::any()
            }
        }
    };
}

tuple_field_kind!(A, B);
tuple_field_kind!(A, B, C);
tuple_field_kind!(A, B, C, D);

/// Autoref probe used by `#[derive(TaskData)]` as
/// `(&&&FieldProbe::<T>::new()).__downbeat_field_meta(depth)`.
///
/// Deref method lookup checks three disjoint priority levels in exact order (`&&&P` → `&&P` → `&P`):
/// 1. [`KnownFieldProbe`] on `&&FieldProbe<T>` (`&self` = `&&&P`) when `T: FieldKind` (zero runtime probing).
/// 2. [`WrappedFieldProbe`] on `&FieldProbe<Wrapper<T>>` (`&self` = `&&P`) for `Option`/`Vec`/sets
///    wrapping a non-`FieldKind` serde type (preserves `Option`/list structure even behind type aliases).
/// 3. [`SerdeFieldProbe`] on `FieldProbe<T>` (`&self` = `&P`) for any other `Serialize + DeserializeOwned`
///    type (detects serde-only unit enums such as enums from another crate).
#[doc(hidden)]
#[derive(Debug)]
pub struct FieldProbe<T>(PhantomData<fn() -> T>);

impl<T> FieldProbe<T> {
    #[must_use]
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for FieldProbe<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Priority 1: compile-time resolution for every [`FieldKind`].
#[doc(hidden)]
pub trait KnownFieldProbe {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta;
}

impl<T: FieldKind> KnownFieldProbe for &&FieldProbe<T> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        T::field_meta(depth)
    }
}

/// Priority 2: standard wrapper around a non-`FieldKind` serde type.
#[doc(hidden)]
pub trait WrappedFieldProbe {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta;
}

impl<T: Serialize + DeserializeOwned> WrappedFieldProbe for &FieldProbe<Option<T>> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        if depth >= MAX_FIELD_KIND_DEPTH {
            return FieldMeta::any();
        }
        FieldMeta {
            kind: FieldType::Option(Box::new(choices::probe::<T>().kind)),
            canonical_type_name: None,
            allows_missing: true,
        }
    }
}

fn wrapped_list_meta<T: Serialize + DeserializeOwned>(depth: u8) -> FieldMeta {
    if depth >= MAX_FIELD_KIND_DEPTH {
        return FieldMeta::any();
    }
    FieldMeta {
        kind: FieldType::List(Box::new(choices::probe::<T>().kind)),
        canonical_type_name: None,
        allows_missing: false,
    }
}

impl<T: Serialize + DeserializeOwned> WrappedFieldProbe for &FieldProbe<Vec<T>> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        wrapped_list_meta::<T>(depth)
    }
}

impl<T: Serialize + DeserializeOwned + Ord> WrappedFieldProbe for &FieldProbe<BTreeSet<T>> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        wrapped_list_meta::<T>(depth)
    }
}

impl<T: Serialize + DeserializeOwned + Eq + Hash, S: BuildHasher + Default> WrappedFieldProbe
    for &FieldProbe<HashSet<T, S>>
{
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        wrapped_list_meta::<T>(depth)
    }
}

impl<T: Serialize + DeserializeOwned> WrappedFieldProbe for &FieldProbe<VecDeque<T>> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        wrapped_list_meta::<T>(depth)
    }
}

/// Priority 3: fallback for any remaining `Serialize + DeserializeOwned` type.
#[doc(hidden)]
pub trait SerdeFieldProbe {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta;
}

impl<T: Serialize + DeserializeOwned> SerdeFieldProbe for FieldProbe<T> {
    fn __downbeat_field_meta(&self, depth: u8) -> FieldMeta {
        if depth >= MAX_FIELD_KIND_DEPTH {
            return FieldMeta::any();
        }
        choices::probe::<T>()
    }
}

/// Used by `#[derive(TaskData)]` on unit-only enums to record each variant's serialized string name
/// when `T` round-trips that string back to a value that serializes identically (excluding
/// non-string serializers, one-way renames, and `#[serde(other)]` collisions).
#[doc(hidden)]
pub fn push_unit_variant<T: Serialize + DeserializeOwned>(values: &mut Vec<String>, variant: &T) {
    let Ok(Value::String(name)) = serde_json::to_value(variant) else {
        return;
    };
    if !values.contains(&name) && choices::round_trips::<T>(&name, false) {
        values.push(name);
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    fn probe<T: FieldKind>() -> FieldMeta {
        (&&&FieldProbe::<T>::new()).__downbeat_field_meta(0)
    }

    #[test]
    fn resolves_jiff_scalars_and_nested_wrappers_without_a_type_id_table() {
        assert_eq!(
            probe::<jiff::civil::Date>(),
            FieldMeta {
                kind: FieldType::Date,
                canonical_type_name: Some("jiff::civil::Date".into()),
                allows_missing: false,
            }
        );
        assert_eq!(
            probe::<Option<jiff::Timestamp>>(),
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::DateTime)),
                canonical_type_name: Some("Option<jiff::Timestamp>".into()),
                allows_missing: true,
            }
        );
        assert_eq!(
            probe::<Vec<jiff::civil::Time>>(),
            FieldMeta {
                kind: FieldType::List(Box::new(FieldType::Time)),
                canonical_type_name: Some("Vec<jiff::civil::Time>".into()),
                allows_missing: false,
            }
        );
        assert_eq!(
            probe::<Option<BTreeSet<jiff::civil::Date>>>(),
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::List(Box::new(FieldType::Date)))),
                canonical_type_name: Some("Option<BTreeSet<jiff::civil::Date>>".into()),
                allows_missing: true,
            }
        );
    }

    #[test]
    fn resolves_type_aliases_and_qualified_wrappers_at_compile_time() {
        type AccountId = u64;
        type MaybeDay = std::option::Option<jiff::civil::Date>;
        type Ids = std::vec::Vec<AccountId>;

        assert_eq!(
            probe::<AccountId>(),
            FieldMeta { kind: FieldType::NotNegative, canonical_type_name: None, allows_missing: false }
        );
        assert_eq!(
            probe::<MaybeDay>(),
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::Date)),
                canonical_type_name: Some("Option<jiff::civil::Date>".into()),
                allows_missing: true,
            }
        );
        assert_eq!(
            probe::<Ids>(),
            FieldMeta {
                kind: FieldType::List(Box::new(FieldType::NotNegative)),
                canonical_type_name: None,
                allows_missing: false,
            }
        );
    }

    #[test]
    #[allow(clippy::needless_borrow)] // Autoderef priority dispatch intentionally takes `&&&FieldProbe`.
    fn autoref_probe_handles_serde_only_enums_and_user_types_named_date() {
        #[derive(Serialize, Deserialize)]
        struct Date;

        #[derive(Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum External {
            Alpha,
            Beta,
        }

        let user_date = (&&&FieldProbe::<Date>::new()).__downbeat_field_meta(0);
        assert_eq!(user_date, FieldMeta { kind: FieldType::Any, canonical_type_name: None, allows_missing: false });

        // Concrete `Option<jiff::civil::Date>` must hit `KnownFieldProbe` (priority 1), not
        // `WrappedFieldProbe` (priority 2), preserving its canonical Jiff type name.
        let opt_jiff_date = (&&&FieldProbe::<Option<jiff::civil::Date>>::new()).__downbeat_field_meta(0);
        assert_eq!(
            opt_jiff_date,
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::Date)),
                canonical_type_name: Some("Option<jiff::civil::Date>".into()),
                allows_missing: true,
            }
        );

        let opt_external = (&&&FieldProbe::<Option<External>>::new()).__downbeat_field_meta(0);
        assert_eq!(
            opt_external,
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::Choice(vec!["alpha".into(), "beta".into()]))),
                canonical_type_name: None,
                allows_missing: true,
            }
        );

        let opt_list_external = (&&&FieldProbe::<Option<Vec<External>>>::new()).__downbeat_field_meta(0);
        assert_eq!(
            opt_list_external,
            FieldMeta {
                kind: FieldType::Option(Box::new(FieldType::List(Box::new(FieldType::Choice(vec![
                    "alpha".into(),
                    "beta".into(),
                ]))))),
                canonical_type_name: None,
                allows_missing: true,
            }
        );
    }
}
