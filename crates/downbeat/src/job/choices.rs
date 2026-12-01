//! The values a person can pick for a field: an enum's unit variants, read from its own serde code.
//!
//! A derived enum decoder asks for an enum and then for its variant by name or by index. A stand-in
//! decoder that answers "variant `index`, with no data" builds each unit variant in turn; encoding
//! it gives the name serde writes, renames applied and aliases left out. Any type that asks for
//! something else, such as a string, a number or an untagged enum, has no values.

use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, IntoDeserializer, VariantAccess, Visitor};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

/// More variants than any enum a person picks from.
const MOST_VARIANTS: u64 = 1_000;

/// The values a person can pick for a field of type `T`: the serialized names of an enum's
/// variants when every variant is a unit variant, in declaration order; empty otherwise. A variant
/// that is not written as a name it reads back, and a `#[serde(other)]` catch-all, are left out.
/// Works through `Option` and newtype structs.
pub fn choices<T: DeserializeOwned + Serialize>() -> Vec<String> {
    let mut values = Vec::new();
    for index in 0..MOST_VARIANTS {
        let seen = Cell::new(Seen::Nothing);
        let built = T::deserialize(Tracer { index, seen: &seen });
        match (seen.get(), built) {
            (Seen::Enum, Ok(value)) => match written_name(&value) {
                // A `#[serde(other)]` variant answers its own index and every one after it: the
                // first repeat names it, and it is a catch-all, not a value to pick.
                Some(name) if values.contains(&name) => {
                    values.retain(|value| *value != name);
                    break;
                }
                Some(name) if serde_json::from_value::<T>(Value::String(name.clone())).is_ok() => values.push(name),
                // Not written as a name it reads back, such as a `skip_serializing` variant.
                _ => {}
            },
            // The decoder refused this index: every variant has been seen.
            (Seen::Enum, Err(_)) => break,
            (Seen::Nothing | Seen::Data, _) => return Vec::new(),
        }
    }
    values
}

/// The string a unit variant is written as, through any `Option` around it.
fn written_name<T: Serialize>(value: &T) -> Option<String> {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => Some(name),
        _ => None,
    }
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

/// Answers an enum's decoder with variant `index` and no data; refuses everything else.
struct Tracer<'a> {
    index: u64,
    seen: &'a Cell<Seen>,
}

impl<'de> de::Deserializer<'de> for Tracer<'_> {
    type Error = Unanswered;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Unanswered> {
        Err(Unanswered)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Unanswered> {
        visitor.visit_some(self)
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
        unit_struct seq tuple tuple_struct map struct identifier ignored_any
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

    #[test]
    fn lists_the_names_serde_writes_in_order_without_aliases_or_skipped_variants() {
        assert_eq!(choices::<Broker>(), ["not_set", "zerodha", "NSE", "upstox"]);
    }

    #[test]
    fn sees_through_an_option_and_a_newtype() {
        #[derive(Serialize, Deserialize)]
        struct Wrapped(Broker);
        assert_eq!(choices::<Option<Broker>>(), ["not_set", "zerodha", "NSE", "upstox"]);
        assert_eq!(choices::<Wrapped>(), ["not_set", "zerodha", "NSE", "upstox"]);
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
        assert_eq!(choices::<Mode>(), ["Fast", "Slow"]);
    }

    #[test]
    fn an_enum_with_data_in_any_variant_has_none() {
        #[derive(Serialize, Deserialize)]
        enum Mixed {
            Plain,
            #[allow(dead_code)]
            WithData(u32),
        }
        assert!(choices::<Mixed>().is_empty());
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
        assert!(choices::<Untagged>().is_empty());
        assert!(choices::<Numbered>().is_empty());
    }

    #[test]
    fn plain_types_have_none() {
        assert!(choices::<String>().is_empty());
        assert!(choices::<u32>().is_empty());
        assert!(choices::<bool>().is_empty());
        assert!(choices::<chrono::NaiveDate>().is_empty());
        assert!(choices::<Vec<Broker>>().is_empty());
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
        assert!(choices::<OneWay>().is_empty());
    }
}
