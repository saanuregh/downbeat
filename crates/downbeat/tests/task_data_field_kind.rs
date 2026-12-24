//! Compile-time `FieldKind` resolution for `#[derive(TaskData)]`: unit enums, type aliases,
//! qualified paths, transparent and non-transparent newtypes, generic/converted fallbacks,
//! variant-level `#[serde(untagged)]`, and `Shape`/`FieldShape` equality.

use downbeat::prelude::*;
use downbeat::{FieldShape, Shape};
use serde::{Deserialize, Serialize};
use serde_json::json;

fn field<'a>(shape: &'a Shape, name: &str) -> &'a FieldShape {
    shape.fields.iter().find(|field| field.name == name).unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TaskData)]
#[serde(rename_all = "snake_case")]
enum Color {
    SkyBlue,
    #[serde(rename = "FOREST")]
    Forest,
    #[serde(skip)]
    #[allow(dead_code)]
    Hidden,
    #[serde(rename(serialize = "one_way_out", deserialize = "one_way_in"))]
    Asymmetric,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ExternalMarket {
    Nse,
    Bse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
#[serde(tag = "kind")]
enum TaggedUnit {
    Alpha,
    Beta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
enum VariantUntagged {
    Fast,
    #[serde(untagged)]
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct WrappedColor(Color);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct OptId(Option<u64>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct TransparentOptId {
    raw: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SerdeOptMarket(Option<ExternalMarket>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct AccountNo {
    raw: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Boxed<T>(T);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
#[serde(from = "ExternalMarket", into = "ExternalMarket")]
struct ConvertedMarket(u8);

impl From<ExternalMarket> for ConvertedMarket {
    fn from(market: ExternalMarket) -> Self {
        match market {
            ExternalMarket::Nse => Self(0),
            ExternalMarket::Bse => Self(1),
        }
    }
}

impl From<ConvertedMarket> for ExternalMarket {
    fn from(value: ConvertedMarket) -> Self {
        if value.0 == 0 { ExternalMarket::Nse } else { ExternalMarket::Bse }
    }
}

type AccountId = u64;
type MaybeTradeDate = std::option::Option<Date>;
type AccountList = std::vec::Vec<AccountId>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct CompileTimeKinds {
    primary: Color,
    secondary: std::option::Option<Color>,
    palette: std::collections::BTreeSet<Color>,
    wrapped: WrappedColor,
    account: AccountId,
    account_no: AccountNo,
    trade_date: MaybeTradeDate,
    accounts: AccountList,
    tagged: TaggedUnit,
    variant_untagged: VariantUntagged,
    boxed_color: Boxed<Color>,
    converted_market: ConvertedMarket,
}

#[test]
fn compile_time_field_kind_handles_task_data_enums_aliases_qualified_paths_and_newtypes() {
    let shape = CompileTimeKinds::shape();
    assert_eq!(field(&shape, "primary").values, ["sky_blue", "FOREST"]);
    assert!(!field(&shape, "primary").list);
    assert_eq!(field(&shape, "secondary").values, ["sky_blue", "FOREST"]);
    assert!(!field(&shape, "secondary").list);
    assert_eq!(field(&shape, "palette").values, ["sky_blue", "FOREST"]);
    assert!(field(&shape, "palette").list);
    assert_eq!(field(&shape, "wrapped").values, ["sky_blue", "FOREST"]);
    assert!(field(&shape, "tagged").values.is_empty(), "tagged unit enums are objects, not strings");
    assert!(
        field(&shape, "variant_untagged").values.is_empty(),
        "an enum with an untagged variant cannot be narrowed to string choices"
    );
    assert_eq!(field(&shape, "boxed_color").values, ["sky_blue", "FOREST"], "generic newtype falls back to serde");
    assert_eq!(field(&shape, "converted_market").values, ["nse", "bse"], "converted type falls back to serde");
    assert_eq!(field(&shape, "trade_date").type_name, "Option<jiff::civil::Date>");
    assert_eq!(field(&shape, "account").type_name, "AccountId");

    let schema = shape.json_schema();
    assert_eq!(schema["properties"]["primary"], json!({ "type": "string", "enum": ["sky_blue", "FOREST"] }));
    assert_eq!(
        schema["properties"]["secondary"],
        json!({ "anyOf": [{ "type": "string", "enum": ["sky_blue", "FOREST"] }, { "type": "null" }] })
    );
    assert_eq!(
        schema["properties"]["palette"],
        json!({ "type": "array", "items": { "type": "string", "enum": ["sky_blue", "FOREST"] } })
    );
    assert_eq!(schema["properties"]["wrapped"], json!({ "type": "string", "enum": ["sky_blue", "FOREST"] }));
    assert_eq!(schema["properties"]["account"], json!({ "type": "integer", "minimum": 0 }));
    assert_eq!(schema["properties"]["account_no"], json!({ "type": "integer", "minimum": 0 }));
    assert_eq!(
        schema["properties"]["trade_date"],
        json!({ "anyOf": [{ "type": "string", "format": "date" }, { "type": "null" }] })
    );
    assert_eq!(
        schema["properties"]["accounts"],
        json!({ "type": "array", "items": { "type": "integer", "minimum": 0 } })
    );
    assert_eq!(schema["properties"]["tagged"], json!({}));
    assert_eq!(schema["properties"]["variant_untagged"], json!({}));
    assert_eq!(schema["properties"]["boxed_color"], json!({ "type": "string", "enum": ["sky_blue", "FOREST"] }));
    assert_eq!(schema["properties"]["converted_market"], json!({ "type": "string", "enum": ["nse", "bse"] }));
    assert_eq!(
        schema["required"],
        json!([
            "primary",
            "palette",
            "wrapped",
            "account",
            "account_no",
            "accounts",
            "tagged",
            "variant_untagged",
            "boxed_color",
            "converted_market",
        ])
    );
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct OptionWrappers {
    non_transparent: OptId,
    transparent: TransparentOptId,
    serde_non_transparent: SerdeOptMarket,
}

#[test]
fn non_transparent_option_newtypes_stay_required_while_transparent_ones_are_optional() {
    // Verify serde's own MissingFieldDeserializer behavior matches our schema.
    assert!(serde_json::from_value::<OptionWrappers>(json!({})).is_err());
    assert!(
        serde_json::from_value::<OptionWrappers>(json!({
            "non_transparent": null,
            "serde_non_transparent": null,
        }))
        .is_ok()
    );

    let schema = OptionWrappers::shape().json_schema();
    assert_eq!(schema["required"], json!(["non_transparent", "serde_non_transparent"]));
    assert_eq!(
        schema["properties"]["non_transparent"],
        json!({ "anyOf": [{ "type": "integer", "minimum": 0 }, { "type": "null" }] })
    );
    assert_eq!(
        schema["properties"]["transparent"],
        json!({ "anyOf": [{ "type": "integer", "minimum": 0 }, { "type": "null" }] })
    );
    assert_eq!(
        schema["properties"]["serde_non_transparent"],
        json!({ "anyOf": [{ "type": "string", "enum": ["nse", "bse"] }, { "type": "null" }] })
    );
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Plain {
    x: String,
}

#[test]
fn derived_shape_equals_hand_constructed_and_json_round_tripped_shapes() {
    let derived = Plain::shape();
    let hand = Shape::with_fields("Plain", vec![FieldShape::new("x", "String")]);
    assert_eq!(derived, hand);
    let round_tripped: Shape = serde_json::from_value(serde_json::to_value(&derived).unwrap()).unwrap();
    assert_eq!(derived, round_tripped);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct RecursiveList(Vec<RecursiveList>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct TransparentTree {
    children: Vec<TransparentTree>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct MutualA(Vec<MutualB>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct MutualB(Option<MutualA>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct RecursiveHolder {
    list: RecursiveList,
    tree: TransparentTree,
    mutual: MutualA,
}

#[test]
fn recursive_task_data_newtypes_terminate_without_stack_overflow() {
    let shape = RecursiveHolder::shape();
    let schema = shape.json_schema();
    assert_eq!(schema["properties"]["list"]["type"], json!("array"));
    assert_eq!(schema["properties"]["tree"]["type"], json!("array"));
    assert_eq!(schema["properties"]["mutual"]["type"], json!("array"));
    assert_eq!(schema["required"], json!(["list", "tree", "mutual"]));
}

macro_rules! transparent_tuple_with_marker {
    ($name:ident, $marker:ty) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
        #[serde(transparent)]
        struct $name(Option<Color>, $marker);
    };
}

transparent_tuple_with_marker!(MacroTransparentColor, std::marker::PhantomData<u8>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct MacroTransparentHolder {
    color: MacroTransparentColor,
}

#[test]
fn transparent_tuple_with_macro_group_phantom_falls_back_to_serde_probe() {
    assert!(serde_json::from_value::<MacroTransparentHolder>(json!({})).is_ok());
    let shape = MacroTransparentHolder::shape();
    assert_eq!(field(&shape, "color").values, ["sky_blue", "FOREST"]);
    let schema = shape.json_schema();
    assert_eq!(schema["required"], json!([]));
    assert_eq!(
        schema["properties"]["color"],
        json!({ "anyOf": [{ "type": "string", "enum": ["sky_blue", "FOREST"] }, { "type": "null" }] })
    );
}
