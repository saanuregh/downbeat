//! The values a person can pick for a field: an enum's unit variants, read from its own serde code.
//!
//! A derived enum decoder asks for an enum and then for its variant by name or by index. A stand-in
//! decoder that answers "variant `index`, with no data" builds each unit variant in turn; encoding
//! it gives the name serde writes, renames applied and aliases left out. Any type that asks for
//! something else, such as a string, a number or an untagged enum, has no values.

use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, IntoDeserializer, SeqAccess, VariantAccess, Visitor};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

/// More variants than any enum a person picks from.
const MOST_VARIANTS: u64 = 1_000;

/// What a person can pick for a field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {
    /// The serialized names of an enum's variants, in declaration order; empty when the field is
    /// not an enum of unit variants or a list of one.
    pub values: Vec<String>,
    /// The field is a list (a `Vec` or a set), each of whose items takes one of `values`.
    pub list: bool,
}

/// What a person can pick for a field of type `T`: an enum's unit variants, or a list of them.
/// A variant that is not written as a name it reads back, and a `#[serde(other)]` catch-all, are
/// left out; an enum with a variant that carries data, and a list of lists, have no values. Works
/// through `Option` and newtype structs.
pub fn choices<T: DeserializeOwned + Serialize>() -> Choices {
    let mut values = Vec::new();
    let mut is_list = false;
    for index in 0..MOST_VARIANTS {
        let seen = Cell::new(Seen::Nothing);
        let list = Cell::new(false);
        let built = T::deserialize(Tracer { index, seen: &seen, list: &list });
        is_list = list.get();
        match (seen.get(), built) {
            (Seen::Enum, Ok(value)) => match written_name(&value, is_list) {
                // A `#[serde(other)]` variant answers its own index and every one after it: the
                // first repeat names it, and it is a catch-all, not a value to pick.
                Some(name) if values.contains(&name) => {
                    values.retain(|value| *value != name);
                    break;
                }
                Some(name) if serde_json::from_value::<T>(written(&name, is_list)).is_ok() => values.push(name),
                // Not written as a name it reads back, such as a `skip_serializing` variant.
                _ => {}
            },
            // The decoder refused this index: every variant has been seen.
            (Seen::Enum, Err(_)) => break,
            (Seen::Nothing | Seen::Data, _) => return Choices::default(),
        }
    }
    // A list with nothing to pick is not offered as one.
    Choices { list: is_list && !values.is_empty(), values }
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
    list: &'a Cell<bool>,
}

impl<'de> de::Deserializer<'de> for Tracer<'_> {
    type Error = Unanswered;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Unanswered> {
        Err(Unanswered)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unanswered> {
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unanswered> {
        // A list of lists has no values to pick.
        if self.list.replace(true) {
            return Err(Unanswered);
        }
        visitor.visit_seq(OneItem(Some(self)))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Unanswered> {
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
    use super::choices;
    use serde::{Deserialize, Serialize};

    /// The values alone, for an enum that is not a list.
    fn choices_of<T: serde::de::DeserializeOwned + Serialize>() -> Vec<String> {
        let found = choices::<T>();
        assert!(!found.list || found.values.is_empty(), "not a list");
        found.values
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Broker {
        NotSet,
        #[serde(alias = "zerodha_kite")]
        Zerodha,
        #[serde(rename = "NSE")]
        Nse,
        #[serde(skip)]
        #[allow(dead_code)]
        Internal,
        Upstox,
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
        #[serde(alias = "zerodha_kite")]
        Zerodha,
        #[serde(rename = "NSE")]
        Nse,
        #[serde(skip)]
        #[allow(dead_code)]
        Internal,
        Upstox,
    }

    #[test]
    fn lists_the_names_serde_writes_in_order_without_aliases_or_skipped_variants() {
        assert_eq!(choices_of::<Broker>(), ["not_set", "zerodha", "NSE", "upstox"]);
    }

    #[test]
    fn sees_through_an_option_and_a_newtype() {
        #[derive(Serialize, Deserialize)]
        struct Wrapped(Broker);
        assert_eq!(choices_of::<Option<Broker>>(), ["not_set", "zerodha", "NSE", "upstox"]);
        assert_eq!(choices_of::<Wrapped>(), ["not_set", "zerodha", "NSE", "upstox"]);
    }

    #[test]
    fn leaves_out_a_catch_all_and_a_variant_it_does_not_write() {
        #[derive(Serialize, Deserialize)]
        enum Mode {
            Fast,
            #[serde(skip_serializing)]
            #[allow(dead_code)]
            Legacy,
            Slow,
            #[serde(other)]
            #[allow(dead_code)]
            Unknown,
        }
        assert_eq!(choices_of::<Mode>(), ["Fast", "Slow"]);
    }

    #[test]
    fn a_list_of_an_enum_lists_its_items_values() {
        let names = ["not_set", "zerodha", "NSE", "upstox"];
        for found in [
            choices::<Vec<Broker>>(),
            choices::<std::collections::BTreeSet<BrokerKey>>(),
            choices::<Option<Vec<Broker>>>(),
        ] {
            assert!(found.list);
            assert_eq!(found.values, names);
        }
        assert!(!choices::<Broker>().list);
    }

    #[test]
    fn a_list_of_lists_or_of_an_enum_with_data_has_none() {
        assert!(choices::<Vec<Vec<Broker>>>().values.is_empty());
        assert!(choices::<Vec<Mixed>>().values.is_empty());
        assert!(choices::<Vec<String>>().values.is_empty());
        assert_eq!(choices::<Vec<OnlyOther>>(), super::Choices::default(), "no values, so not a list");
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
        assert!(choices_of::<chrono::NaiveDate>().is_empty());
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
