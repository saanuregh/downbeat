//! Fallback type inspection for field types that do not implement [`super::FieldKind`] (such as a
//! serde-only unit enum from another crate).
//!
//! A derived enum decoder asks for an enum and then for its variant by name or by index. A stand-in
//! decoder that answers "variant `index`, with no data" builds each unit variant in turn; encoding
//! it gives the name serde writes, renames applied and aliases left out. Types implementing
//! [`super::FieldKind`] (all primitives, `jiff` types, `Uuid`, standard wrappers around them, and
//! every `#[derive(TaskData)]` struct or enum) never run this probe.

use std::cell::{Cell, RefCell};
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, IntoDeserializer, SeqAccess, VariantAccess, Visitor};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{FieldMeta, FieldType};

/// More variants than any enum a person picks from.
const MOST_VARIANTS: u64 = 1_000;

/// Maximum wrapper layers (`Option` / sequence) traced when probing a non-`FieldKind` serde type.
const MAX_WRAPPER_DEPTH: usize = 2;

/// Maximum nested newtype structs traced before bailing out on pathological decoders.
const MAX_NEWTYPE_DEPTH: u8 = 8;

/// Infers [`FieldMeta`] for a non-`FieldKind` serde type `T`: unit-enum choices, `Option` /
/// sequence wrappers around them (or around opaque types), or [`FieldType::Any`].
///
/// A variant that does not round-trip to the same JSON string, and a `#[serde(other)]` catch-all,
/// are left out; an enum with any data-carrying variant yields no choices. `allows_missing` is true
/// only when `T` asks for `deserialize_option` before any `deserialize_newtype_struct` (matching
/// serde's `MissingFieldDeserializer`).
pub(super) fn probe<T: DeserializeOwned + Serialize>() -> FieldMeta {
    let mut values = Vec::new();
    let mut observed_wrappers = Vec::new();
    let mut allows_missing = false;
    for index in 0..MOST_VARIANTS {
        let seen = Cell::new(Seen::Nothing);
        let newtype_depth = Cell::new(0_u8);
        let first_is_option = Cell::new(false);
        let wrappers = RefCell::new(Vec::new());
        let built = T::deserialize(Tracer {
            index,
            seen: &seen,
            newtype_depth: &newtype_depth,
            first_is_option: &first_is_option,
            wrappers: &wrappers,
        });
        let current_wrappers = wrappers.into_inner();
        let is_list = current_wrappers.contains(&Wrapper::Seq);
        if index == 0 {
            allows_missing = first_is_option.get();
            observed_wrappers = current_wrappers;
        }
        match (seen.get(), built) {
            (Seen::Enum, Ok(value)) => match written_name(&value, is_list) {
                // A `#[serde(other)]` variant answers its own index and every one after it: the
                // first repeat names it, and it is a catch-all, not a value to pick.
                Some(name) if values.contains(&name) => {
                    values.retain(|value| *value != name);
                    break;
                }
                Some(name) if round_trips::<T>(&name, is_list) => values.push(name),
                // Not written as a name it reads back identically (e.g. `skip_serializing` or
                // asymmetric rename colliding with `#[serde(other)]`).
                _ => {}
            },
            // The decoder refused this index: every variant has been seen.
            (Seen::Enum, Err(_)) => break,
            (Seen::Nothing | Seen::Data, _) => {
                values.clear();
                break;
            }
        }
    }
    let leaf = if values.is_empty() { FieldType::Any } else { FieldType::Choice(values) };
    let kind = observed_wrappers.into_iter().rev().fold(leaf, |inner, wrapper| match wrapper {
        Wrapper::Option => FieldType::Option(Box::new(inner)),
        Wrapper::Seq => FieldType::List(Box::new(inner)),
    });
    FieldMeta { kind, canonical_type_name: None, allows_missing }
}

/// Whether `name` (or `[name]` for a sequence) decodes into `T` and re-encodes to the same JSON.
pub(super) fn round_trips<T: DeserializeOwned + Serialize>(name: &str, list: bool) -> bool {
    let payload = written(name, list);
    serde_json::from_value::<T>(payload.clone())
        .ok()
        .and_then(|value| serde_json::to_value(&value).ok())
        .is_some_and(|encoded| encoded == payload)
}

/// The name a unit variant is written as, through any `Option` around it, and in a list of one.
fn written_name<T: Serialize>(value: &T, list: bool) -> Option<String> {
    match (serde_json::to_value(value), list) {
        (Ok(Value::String(name)), false) => Some(name),
        (Ok(Value::Array(mut items)), true) if items.len() == 1 => match items.pop() {
            Some(Value::String(name)) => Some(name),
            _ => None,
        },
        _ => None,
    }
}

/// A value of one name, or a list of it.
fn written(name: &str, list: bool) -> Value {
    let name = Value::String(name.to_owned());
    if list { Value::Array(vec![name]) } else { name }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrapper {
    Option,
    Seq,
}

#[derive(Clone, Copy)]
enum Seen {
    Nothing,
    Enum,
    Data,
}

/// The only error the stand-in decoder gives: it cannot answer what was asked.
#[derive(Debug)]
struct Unanswered;

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a unit variant")
    }
}

impl std::error::Error for Unanswered {}

impl de::Error for Unanswered {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Unanswered
    }
}

/// Answers an enum's decoder with variant `index` and no data, and a list's with one such item;
/// refuses everything else.
struct Tracer<'a> {
    index: u64,
    seen: &'a Cell<Seen>,
    newtype_depth: &'a Cell<u8>,
    first_is_option: &'a Cell<bool>,
    wrappers: &'a RefCell<Vec<Wrapper>>,
}

impl<'de> de::Deserializer<'de> for Tracer<'_> {
    type Error = Unanswered;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Unanswered> {
        Err(Unanswered)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unanswered> {
        let mut wrappers = self.wrappers.borrow_mut();
        if wrappers.is_empty() && self.newtype_depth.get() == 0 {
            self.first_is_option.set(true);
        }
        if wrappers.len() >= MAX_WRAPPER_DEPTH {
            return Err(Unanswered);
        }
        wrappers.push(Wrapper::Option);
        drop(wrappers);
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unanswered> {
        let mut wrappers = self.wrappers.borrow_mut();
        if wrappers.len() >= MAX_WRAPPER_DEPTH {
            return Err(Unanswered);
        }
        let nested_seq = wrappers.contains(&Wrapper::Seq);
        wrappers.push(Wrapper::Seq);
        drop(wrappers);
        // A list of lists has no flat choices to pick.
        if nested_seq {
            return Err(Unanswered);
        }
        visitor.visit_seq(OneItem(Some(self)))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Unanswered> {
        let depth = self.newtype_depth.get();
        if depth >= MAX_NEWTYPE_DEPTH {
            return Err(Unanswered);
        }
        self.newtype_depth.set(depth + 1);
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Unanswered> {
        self.seen.set(Seen::Enum);
        visitor.visit_enum(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit
        unit_struct tuple tuple_struct map struct identifier ignored_any
    }
}

/// A list of one item, answered by the tracer.
struct OneItem<'a>(Option<Tracer<'a>>);

impl<'de> SeqAccess<'de> for OneItem<'_> {
    type Error = Unanswered;

    fn next_element_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<Option<S::Value>, Unanswered> {
        self.0.take().map(|tracer| seed.deserialize(tracer)).transpose()
    }
}

impl<'de> EnumAccess<'de> for Tracer<'_> {
    type Error = Unanswered;
    type Variant = Self;

    fn variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<(S::Value, Self), Unanswered> {
        let variant = seed.deserialize(IntoDeserializer::<Unanswered>::into_deserializer(self.index))?;
        Ok((variant, self))
    }
}

impl<'de> VariantAccess<'de> for Tracer<'_> {
    type Error = Unanswered;

    fn unit_variant(self) -> Result<(), Unanswered> {
        Ok(())
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, _seed: S) -> Result<S::Value, Unanswered> {
        self.seen.set(Seen::Data);
        Err(Unanswered)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value, Unanswered> {
        self.seen.set(Seen::Data);
        Err(Unanswered)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Unanswered> {
        self.seen.set(Seen::Data);
        Err(Unanswered)
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::{FieldType, probe};

    /// The published `(values, list)` pair for a probed serde type.
    fn choices_of<T: serde::de::DeserializeOwned + Serialize>() -> Vec<String> {
        let (values, list) = probe::<T>().kind.published_choices();
        assert!(!list || values.is_empty(), "not a list");
        values
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Broker {
        NotSet,
        #[serde(alias = "north_desk")]
        North,
        #[serde(rename = "NSE")]
        Nse,
        #[serde(skip)]
        #[allow(dead_code)]
        Internal,
        South,
    }

    #[derive(Serialize, Deserialize)]
    enum Mixed {
        Plain,
        #[allow(dead_code)]
        WithData(u32),
    }

    #[derive(Serialize, Deserialize)]
    enum OnlyOther {
        #[serde(other)]
        #[allow(dead_code)]
        Unknown,
    }

    /// `Broker` with an order, for a set.
    #[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
    #[serde(rename_all = "snake_case")]
    enum BrokerKey {
        NotSet,
        #[serde(alias = "north_desk")]
        North,
        #[serde(rename = "NSE")]
        Nse,
        #[serde(skip)]
        #[allow(dead_code)]
        Internal,
        South,
    }

    #[test]
    fn lists_the_names_serde_writes_in_order_without_aliases_or_skipped_variants() {
        assert_eq!(choices_of::<Broker>(), ["not_set", "north", "NSE", "south"]);
    }

    #[test]
    fn sees_through_an_option_and_a_newtype() {
        #[derive(Serialize, Deserialize)]
        struct Wrapped(Broker);
        assert_eq!(choices_of::<Option<Broker>>(), ["not_set", "north", "NSE", "south"]);
        assert_eq!(choices_of::<Wrapped>(), ["not_set", "north", "NSE", "south"]);
    }

    #[test]
    fn leaves_out_a_catch_all_and_a_variant_it_does_not_write_or_round_trip() {
        #[derive(Serialize, Deserialize)]
        enum Mode {
            Fast,
            #[serde(skip_serializing)]
            #[allow(dead_code)]
            Legacy,
            #[serde(rename(serialize = "s_only", deserialize = "d_only"))]
            Asymmetric,
            Slow,
            #[serde(other)]
            #[allow(dead_code)]
            Unknown,
        }
        assert_eq!(choices_of::<Mode>(), ["Fast", "Slow"]);
    }

    #[test]
    fn a_list_of_an_enum_lists_its_items_values() {
        let names = ["not_set", "north", "NSE", "south"];
        for found in [
            probe::<Vec<Broker>>().kind,
            probe::<std::collections::BTreeSet<BrokerKey>>().kind,
            probe::<Option<Vec<Broker>>>().kind,
        ] {
            let (values, list) = found.published_choices();
            assert!(list);
            assert_eq!(values, names);
        }
        assert!(!probe::<Broker>().kind.published_choices().1);
    }

    #[test]
    fn a_list_of_lists_or_of_an_enum_with_data_has_no_published_choices() {
        assert_eq!(probe::<Vec<Vec<Broker>>>().kind.published_choices(), (vec![], false));
        assert_eq!(probe::<Vec<Mixed>>().kind.published_choices(), (vec![], false));
        assert_eq!(probe::<Vec<String>>().kind.published_choices(), (vec![], false));
        assert_eq!(probe::<Vec<OnlyOther>>().kind.published_choices(), (vec![], false));
        assert_eq!(
            probe::<Vec<Vec<Broker>>>().kind,
            FieldType::List(Box::new(FieldType::List(Box::new(FieldType::Any))))
        );
    }

    #[test]
    fn stops_safely_on_recursive_sequences_behind_nested_options_and_tracks_missing_key_support() {
        #[derive(Serialize, Deserialize)]
        struct Recursive(Vec<Recursive>);

        #[derive(Serialize, Deserialize)]
        struct NonTransparentOpt(Option<Broker>);

        #[derive(Serialize, Deserialize)]
        #[serde(transparent)]
        struct TransparentOpt(Option<Broker>);

        let rec = probe::<Option<Option<Recursive>>>();
        assert_eq!(rec.kind, FieldType::Option(Box::new(FieldType::Option(Box::new(FieldType::Any)))));
        assert!(rec.allows_missing);

        let deep_list = probe::<Option<Option<Vec<Broker>>>>();
        assert_eq!(deep_list.kind, FieldType::Option(Box::new(FieldType::Option(Box::new(FieldType::Any)))));
        assert!(deep_list.kind.published_choices().0.is_empty());

        let non_trans = probe::<NonTransparentOpt>();
        assert_eq!(non_trans.kind.published_choices().0, ["not_set", "north", "NSE", "south"]);
        assert!(!non_trans.allows_missing, "serde MissingFieldDeserializer rejects non-transparent newtypes");

        let trans = probe::<TransparentOpt>();
        assert_eq!(trans.kind.published_choices().0, ["not_set", "north", "NSE", "south"]);
        assert!(trans.allows_missing, "transparent option accepts missing keys");
    }

    #[test]
    fn an_enum_with_data_in_any_variant_has_none() {
        assert!(choices_of::<Mixed>().is_empty());
    }

    #[test]
    fn an_enum_read_another_way_has_none() {
        #[derive(Serialize, Deserialize)]
        #[serde(untagged)]
        enum Untagged {
            A,
            B,
        }
        /// Written as its number, as `serde_repr` would.
        #[derive(Clone, Copy)]
        enum Numbered {
            One = 1,
        }
        impl Serialize for Numbered {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_u8(*self as u8)
            }
        }
        impl<'de> Deserialize<'de> for Numbered {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                u8::deserialize(deserializer).map(|_| Numbered::One)
            }
        }
        assert!(choices_of::<Untagged>().is_empty());
        assert!(choices_of::<Numbered>().is_empty());
    }

    #[test]
    fn plain_types_have_none() {
        assert!(choices_of::<String>().is_empty());
        assert!(choices_of::<u32>().is_empty());
        assert!(choices_of::<bool>().is_empty());
        assert!(choices_of::<jiff::civil::Date>().is_empty());
    }

    #[test]
    fn an_enum_whose_written_name_it_does_not_read_back_has_none() {
        /// Writes a name its own decoder refuses.
        #[derive(Deserialize)]
        enum OneWay {
            Here,
        }
        impl Serialize for OneWay {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str("There")
            }
        }
        assert!(choices_of::<OneWay>().is_empty());
    }
}
