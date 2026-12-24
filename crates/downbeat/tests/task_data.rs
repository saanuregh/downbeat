//! What `#[derive(TaskData)]` publishes about each field (values to pick from, descriptions, names
//! and the JSON Schema) and what it compares, and the shape and identity of an output with or
//! without it.

use downbeat::prelude::*;
use downbeat::{FieldShape, Shape};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Venue {
    Nse,
    Bse,
}

/// Which exchange's files to read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Fetch {
    /// The exchange whose files to read.
    ///
    /// Each one publishes at its own time.
    exchange: Venue,
    /// Leave empty for every segment.
    segment: Option<Venue>,
    day: Date,
    #[serde(deserialize_with = "any_venue")]
    read_by_hand: Venue,
    also: Vec<Venue>,
}

fn any_venue<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Venue, D::Error> {
    Venue::deserialize(deserializer)
}

/// A type with no serde code, which serde never reads in the structs below.
#[derive(Debug, Clone, PartialEq, Default)]
struct Stamp(u64);

fn stamp<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Stamp, D::Error> {
    u64::deserialize(deserializer).map(Stamp)
}

fn write_stamp<S: serde::Serializer>(stamp: &Stamp, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(stamp.0)
}

/// Fields serde skips, reads with the product's functions after a list-form option, or a struct
/// converted through another type: the derive must not ask their types for values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Unread {
    #[serde(skip)]
    skipped: Stamp,
    #[serde(rename(deserialize = "read"), deserialize_with = "stamp", serialize_with = "write_stamp")]
    read_by_hand: Stamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(from = "RawStamped", into = "RawStamped")]
struct Stamped {
    stamp: Stamp,
}

#[derive(Serialize, Deserialize)]
struct RawStamped {
    stamp: u64,
}

impl From<RawStamped> for Stamped {
    fn from(raw: RawStamped) -> Self {
        Stamped { stamp: Stamp(raw.stamp) }
    }
}

impl From<Stamped> for RawStamped {
    fn from(stamped: Stamped) -> Self {
        RawStamped { stamp: stamped.stamp.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(bound(deserialize = "T: serde::de::DeserializeOwned"))]
struct Tagged<T: Serialize + serde::de::DeserializeOwned + Send + Sync + 'static> {
    tag: T,
    exchange: Venue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Envelope<T> {
    payload: T,
    exchange: Venue,
}

struct NonSerde;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(bound = "")]
struct PhantomTagged<T> {
    marker: std::marker::PhantomData<T>,
    exchange: Venue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(bound(serialize = "[u8; N]: Serialize", deserialize = "[u8; N]: serde::Deserialize<'de>"))]
struct FixedBytes<const N: usize> {
    bytes: [u8; N],
    exchange: Venue,
}

mod a {
    pub(super) use super::Venue;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Borrowed<'a> {
    text: std::borrow::Cow<'a, str>,
    venue: a::Venue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[allow(dead_code)]
struct BorrowedRef<'a> {
    #[serde(borrow)]
    text: &'a str,
    venue: a::Venue,
}

mod derive_hygiene {
    #[allow(unused_macros)]
    macro_rules! vec {
        ($($t:tt)*) => {
            compile_error!("unqualified vec! used by derive")
        };
    }

    #[allow(dead_code)]
    trait ToOwned {
        fn to_owned(&self) -> !;
    }

    impl ToOwned for str {
        fn to_owned(&self) -> ! {
            unreachable!()
        }
    }

    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, downbeat::TaskData)]
    pub(super) struct Shadowed {
        /// A field with a doc comment in a shadowed scope.
        pub(super) count: u32,
    }
}

fn field<'a>(shape: &'a Shape, name: &str) -> &'a FieldShape {
    shape.fields.iter().find(|field| field.name == name).unwrap()
}

#[test]
fn a_list_of_an_enum_lists_its_items_values() {
    let shape = Fetch::shape();
    let also = field(&shape, "also");
    assert_eq!(also.values, ["nse", "bse"]);
    assert!(also.list);
    assert!(!field(&shape, "exchange").list);
    assert_eq!(
        shape.json_schema()["properties"]["also"],
        json!({ "type": "array", "items": { "type": "string", "enum": ["nse", "bse"] } })
    );
}

#[test]
fn a_field_serde_does_not_read_with_its_own_type_lists_none() {
    assert!(Unread::shape().fields.iter().all(|field| field.values.is_empty()));
    assert!(Stamped::shape().fields.iter().all(|field| field.values.is_empty()));
}

#[test]
fn a_field_read_its_own_way_or_of_a_generic_type_lists_none() {
    assert!(field(&Fetch::shape(), "read_by_hand").values.is_empty());
    let tagged = Tagged::<Venue>::shape();
    assert!(field(&tagged, "tag").values.is_empty());
    assert_eq!(field(&tagged, "exchange").values, ["nse", "bse"]);
}

#[test]
fn generic_task_data_works_for_unbounded_type_const_phantom_and_lifetime_params() {
    let envelope = Envelope::<u32>::shape();
    assert!(field(&envelope, "payload").values.is_empty());
    assert_eq!(field(&envelope, "exchange").values, ["nse", "bse"]);

    let phantom = PhantomTagged::<NonSerde>::shape();
    assert!(field(&phantom, "marker").values.is_empty());
    assert_eq!(field(&phantom, "exchange").values, ["nse", "bse"]);

    let fixed = FixedBytes::<4>::shape();
    assert!(field(&fixed, "bytes").values.is_empty());
    assert_eq!(field(&fixed, "exchange").values, ["nse", "bse"]);

    let borrowed = Borrowed::<'static>::shape();
    assert!(field(&borrowed, "text").values.is_empty());
    assert_eq!(field(&borrowed, "venue").values, ["nse", "bse"]);

    let shadowed = derive_hygiene::Shadowed::shape();
    assert_eq!(
        field(&shadowed, "count").description.as_deref(),
        Some("A field with a doc comment in a shadowed scope.")
    );
}

#[test]
fn the_schema_lists_the_values_and_descriptions() {
    let schema = Fetch::shape().json_schema();
    assert_eq!(
        schema["properties"]["exchange"],
        json!({
            "type": "string",
            "enum": ["nse", "bse"],
            "description": "The exchange whose files to read.\n\nEach one publishes at its own time.",
        })
    );
    assert_eq!(
        schema["properties"]["segment"],
        json!({
            "anyOf": [{ "type": "string", "enum": ["nse", "bse"] }, { "type": "null" }],
            "description": "Leave empty for every segment.",
        })
    );
    assert_eq!(schema["properties"]["day"], json!({ "type": "string", "format": "date" }));
}

#[test]
fn the_shape_leaves_out_empty_values_and_descriptions() {
    let published = serde_json::to_value(Fetch::shape()).unwrap();
    assert_eq!(published["fields"][2], json!({ "name": "day", "type_name": "jiff::civil::Date", "compared": true }));
}

/// Named as serde names them: camelCase for the struct, with one field's own name, and fields
/// serde skips one way or both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(rename_all = "camelCase")]
struct OrderRequest {
    account_id: u32,
    #[task_data(not_compared)]
    request_id: String,
    #[serde(rename = "Kind")]
    order_kind: String,
    #[serde(skip)]
    cache: Option<u32>,
    #[serde(skip_deserializing)]
    computed: u32,
    #[serde(skip_serializing)]
    written_never: u32,
}

#[test]
fn the_shape_names_fields_as_serde_reads_them_and_leaves_out_what_it_never_reads() {
    let names: Vec<String> = OrderRequest::shape().fields.into_iter().map(|field| field.name).collect();
    assert_eq!(names, ["accountId", "requestId", "Kind", "writtenNever"]);
}

#[test]
fn a_not_compared_field_of_a_renamed_struct_does_not_change_identity() {
    let a = OrderRequest {
        account_id: 7,
        request_id: "first".into(),
        order_kind: "buy".into(),
        cache: None,
        computed: 0,
        written_never: 0,
    };
    let b = OrderRequest { request_id: "second".into(), ..a.clone() };
    assert_eq!(a.identity(), b.identity());
    assert_ne!(a.identity(), OrderRequest { account_id: 8, ..a.clone() }.identity());
}

// ---- A `not_compared` field counts nowhere: not in a struct of its own, and not in one that holds it.

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Line {
    id: u32,
    #[task_data(not_compared)]
    noted_at: String,
}

fn line(id: u32, noted_at: &str) -> Line {
    Line { id, noted_at: noted_at.into() }
}

/// Holds `Line` every way a struct can: as a field, renamed, in a list, in an option, in a field
/// serde leaves out when empty, and in a field of another type next to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(rename_all = "camelCase")]
struct Order {
    first_line: Line,
    #[serde(rename = "other")]
    second_line: Line,
    lines: Vec<Line>,
    maybe: Option<Line>,
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out_when_none: Option<Line>,
    venue: Venue,
}

/// Two levels down, and next to a `not_compared` field of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Batch {
    order: Order,
    #[task_data(not_compared)]
    sent_by: String,
}

fn order(noted_at: &str) -> Order {
    Order {
        first_line: line(1, noted_at),
        second_line: line(2, noted_at),
        lines: vec![line(3, noted_at)],
        maybe: Some(line(4, noted_at)),
        left_out_when_none: Some(line(5, noted_at)),
        venue: Venue::Nse,
    }
}

#[test]
fn a_not_compared_field_of_a_nested_struct_does_not_change_identity() {
    assert_eq!(order("monday").identity(), order("tuesday").identity());
    let other_id = Order { first_line: line(9, "monday"), ..order("monday") };
    assert_ne!(order("monday").identity(), other_id.identity(), "a compared field still counts");

    let batch = |noted_at: &str, sent_by: &str| Batch { order: order(noted_at), sent_by: sent_by.into() };
    assert_eq!(batch("monday", "ana").identity(), batch("tuesday", "ben").identity());

    let empty = Order { left_out_when_none: None, ..order("monday") };
    assert!(empty.identity().get("leftOutWhenNone").is_none(), "a field serde leaves out stays out");
}

#[test]
fn identity_is_the_whole_value_when_nothing_is_left_out() {
    let candles_like = Fetch {
        exchange: Venue::Nse,
        segment: None,
        day: date!("2026-11-20"),
        read_by_hand: Venue::Bse,
        also: vec![Venue::Bse],
    };
    assert_eq!(candles_like.identity(), serde_json::to_value(&candles_like).unwrap());
    let envelope = Envelope { payload: line(1, "monday"), exchange: Venue::Nse };
    assert_eq!(
        envelope.identity(),
        serde_json::to_value(&envelope).unwrap(),
        "a field of a generic type is compared whole: the derive cannot see its type"
    );
}

// ---- A field serde fills with its default may be left out.

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Defaults {
    needed: u32,
    #[serde(default)]
    limit: u32,
    #[serde(default = "seven")]
    days: u32,
    optional: Option<u32>,
}

fn seven() -> u32 {
    7
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TaskData)]
#[serde(default)]
struct AllDefaults {
    limit: u32,
    note: String,
}

#[test]
fn a_field_with_a_default_is_not_required() {
    assert_eq!(Defaults::shape().json_schema()["required"], json!(["needed"]));
    assert!(field(&Defaults::shape(), "limit").has_default);
    assert!(!field(&Defaults::shape(), "needed").has_default);
    assert_eq!(AllDefaults::shape().json_schema()["required"], json!([]));
    assert_eq!(
        serde_json::to_value(Defaults::shape()).unwrap()["fields"][1],
        json!({ "name": "limit", "type_name": "u32", "compared": true, "has_default": true })
    );
}

// ---- An output is any serde type: one that derives `TaskData` keeps its form, any other is JSON.

/// Serde only, as a type from another crate is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct InsertSummary {
    inserted: u32,
}

#[task]
async fn inserts(_run: Run) -> TaskResult<InsertSummary> {
    Ok(InsertSummary { inserted: 1 })
}

#[task]
async fn inserts_many(_run: Run) -> TaskResult<Vec<InsertSummary>> {
    Ok(Vec::new())
}

#[task]
async fn inserts_wrapped(_run: Run) -> TaskResult<Json<Vec<InsertSummary>>> {
    Ok(Json(Vec::new()))
}

#[task]
async fn reads_lines(_run: Run) -> TaskResult<Batch> {
    Ok(Batch { order: order("monday"), sent_by: "ana".into() })
}

#[task]
async fn reads_line_lists(_run: Run) -> TaskResult<Vec<Line>> {
    Ok(vec![line(1, "monday")])
}

#[task]
async fn does_its_work(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// A handle written by hand, which gets `Task`'s defaults.
#[derive(Debug, Clone, Copy)]
struct HandWritten;

impl Task for HandWritten {
    type Input = ();
    type Output = ();
    const NAME: &'static str = "hand_written";
}

#[test]
fn a_serde_only_output_has_a_name_and_no_field() {
    let shape = inserts::output_shape();
    assert_eq!((shape.type_name.as_str(), shape.fields.len()), ("InsertSummary", 0));
    assert_eq!(inserts_many::output_shape().type_name, "Vec<InsertSummary>", "every path inside is shortened");
    assert_eq!(inserts_wrapped::output_shape().type_name, "Vec<InsertSummary>", "as `Json` names it");
    assert_eq!(Json::<Vec<InsertSummary>>::shape().type_name, "Vec<InsertSummary>");
    let summary = InsertSummary { inserted: 5 };
    assert_eq!(inserts::output_identity(&summary), json!({ "inserted": 5 }), "compared whole");
}

#[test]
fn a_derived_output_keeps_its_fields() {
    assert_eq!(reads_lines::output_shape(), Batch::shape());
    assert_eq!(reads_line_lists::output_shape(), Vec::<Line>::shape(), "the lookup follows the type inside");
    let (monday, tuesday) = (order("monday"), order("tuesday"));
    let batch = Batch { order: monday, sent_by: "ana".into() };
    assert_eq!(reads_lines::output_identity(&batch), batch.identity(), "without its `not_compared` fields");
    assert_eq!(
        reads_lines::output_identity(&batch),
        reads_lines::output_identity(&Batch { order: tuesday, sent_by: "ben".into() })
    );
}

#[test]
fn the_default_shape_of_unit_is_named_unit() {
    assert_eq!(HandWritten::output_shape().type_name, "()");
    assert_eq!(HandWritten::output_shape(), <()>::shape());
    assert_eq!(does_its_work::output_shape(), <()>::shape());
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct ReadByFunction {
    #[serde(deserialize_with = "read_limit")]
    limit: Option<u32>,
    #[serde(default, deserialize_with = "read_limit")]
    defaulted: Option<u32>,
    plain: Option<u32>,
}

fn read_limit<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<u32>, D::Error> {
    Option::<u32>::deserialize(from)
}

// Serde fills in a missing `Option` only when it reads it itself.
#[test]
fn an_option_read_by_a_function_is_required() {
    assert_eq!(ReadByFunction::shape().json_schema()["required"], json!(["limit"]));
    assert!(serde_json::from_value::<ReadByFunction>(json!({})).is_err());
    assert!(serde_json::from_value::<ReadByFunction>(json!({ "limit": null })).is_ok());
}

// ---- `#[cfg(...)]` fields, tuple structs, enums, transparent structs, and bounded generics.

#[cfg(not(target_os = "linux"))]
struct NonExistentCfgType;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct CfgFields {
    id: u32,
    #[cfg(target_os = "linux")]
    #[task_data(not_compared)]
    active_note: String,
    #[cfg(not(target_os = "linux"))]
    #[task_data(not_compared)]
    disabled_missing: NonExistentCfgType,
    #[cfg(not(target_os = "linux"))]
    disabled_plain: String,
}

#[test]
fn cfg_gated_fields_follow_their_cfg_in_shape_and_identity() {
    let names: Vec<String> = CfgFields::shape().fields.into_iter().map(|field| field.name).collect();
    assert_eq!(names, ["id", "active_note"]);
    let a = CfgFields { id: 1, active_note: "a".into() };
    let b = CfgFields { id: 1, active_note: "b".into() };
    assert_eq!(a.identity(), b.identity());
    assert_eq!(a.identity(), json!({ "id": 1 }));
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct TupleNewtype(Line);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct TuplePair(Line, Venue);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct TupleWithSkip(#[serde(skip)] u32, Line);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct TransparentLine {
    inner: Line,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
#[serde(bound = "")]
struct TransparentWithPhantom<M> {
    inner: Line,
    _marker: std::marker::PhantomData<M>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
#[serde(bound = "")]
struct TransparentTupleWithPhantom<M>(Line, std::marker::PhantomData<M>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(transparent)]
struct TransparentIgnored {
    #[task_data(not_compared)]
    inner: Line,
}

fn write_line_slug<S: serde::Serializer>(line: &Line, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format!("line-{}", line.id))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(rename_all = "snake_case")]
enum ExternalAction {
    Unit,
    OneLine(Line),
    TwoLines(Line, Venue),
    Named {
        #[serde(rename = "primary")]
        first: Line,
        venue: Venue,
    },
    #[serde(serialize_with = "write_line_slug")]
    CustomSlug(Line),
    Flattened {
        #[serde(flatten)]
        inner: FlattenedInner,
    },
    #[serde(untagged)]
    Direct(Line),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct FlattenedInner {
    id: u32,
    #[task_data(not_compared)]
    day: String,
    inner: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum InternalAction {
    OneLine(Line),
    Named { first: Line, venue: Venue },
    Ignored(TransparentIgnored),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(tag = "t", content = "c")]
enum AdjacentAction {
    One(Line),
    Two(Line, Venue),
    Named { first: Line },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(untagged)]
enum UntaggedAction {
    One(Line),
    Two(Line, Venue),
    Named { first: Line },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
#[serde(bound(deserialize = "T: TaskData"))]
struct BoundedEnvelope<T: TaskData> {
    payload: T,
    items: Vec<T>,
    maybe: Option<T>,
}

#[test]
fn tuple_structs_transparent_enums_and_bounded_generics_strip_nested_not_compared() {
    assert_eq!(TupleNewtype(line(1, "mon")).identity(), TupleNewtype(line(1, "tue")).identity());
    assert_eq!(TupleNewtype(line(1, "mon")).identity(), json!({ "id": 1 }));

    assert_eq!(TuplePair(line(1, "mon"), Venue::Nse).identity(), TuplePair(line(1, "tue"), Venue::Nse).identity());
    assert_eq!(TuplePair(line(1, "mon"), Venue::Nse).identity(), json!([{ "id": 1 }, "nse"]));

    assert_eq!(TupleWithSkip(1, line(2, "mon")).identity(), TupleWithSkip(9, line(2, "tue")).identity());
    assert_eq!(TupleWithSkip(1, line(2, "mon")).identity(), json!([{ "id": 2 }]));

    assert_eq!(TransparentLine { inner: line(3, "mon") }.identity(), json!({ "id": 3 }));
    assert_eq!(
        TransparentWithPhantom::<NonSerde> { inner: line(4, "mon"), _marker: std::marker::PhantomData }.identity(),
        json!({ "id": 4 })
    );
    assert_eq!(
        TransparentTupleWithPhantom::<NonSerde>(line(5, "mon"), std::marker::PhantomData).identity(),
        json!({ "id": 5 })
    );

    assert_eq!(ExternalAction::Unit.identity(), json!("unit"));
    assert_eq!(ExternalAction::OneLine(line(1, "mon")).identity(), json!({ "one_line": { "id": 1 } }));
    assert_eq!(
        ExternalAction::TwoLines(line(1, "mon"), Venue::Bse).identity(),
        json!({ "two_lines": [{ "id": 1 }, "bse"] })
    );
    assert_eq!(
        ExternalAction::Named { first: line(1, "mon"), venue: Venue::Nse }.identity(),
        json!({ "named": { "primary": { "id": 1 }, "venue": "nse" } })
    );
    assert_eq!(ExternalAction::CustomSlug(line(7, "mon")).identity(), json!({ "custom_slug": "line-7" }));
    assert_eq!(ExternalAction::Direct(line(8, "mon")).identity(), json!({ "id": 8 }));
    assert_eq!(
        ExternalAction::Flattened { inner: FlattenedInner { id: 1, day: "mon".into(), inner: "ok".into() } }.identity(),
        json!({ "flattened": { "id": 1, "inner": "ok" } })
    );

    assert_eq!(InternalAction::OneLine(line(1, "mon")).identity(), json!({ "kind": "one_line", "id": 1 }));
    assert_eq!(
        InternalAction::Named { first: line(1, "mon"), venue: Venue::Nse }.identity(),
        json!({ "kind": "named", "first": { "id": 1 }, "venue": "nse" })
    );
    assert_eq!(
        InternalAction::Ignored(TransparentIgnored { inner: line(9, "mon") }).identity(),
        json!({ "kind": "ignored" })
    );

    assert_eq!(AdjacentAction::One(line(1, "mon")).identity(), json!({ "t": "One", "c": { "id": 1 } }));
    assert_eq!(
        AdjacentAction::Two(line(1, "mon"), Venue::Nse).identity(),
        json!({ "t": "Two", "c": [{ "id": 1 }, "nse"] })
    );
    assert_eq!(
        AdjacentAction::Named { first: line(1, "mon") }.identity(),
        json!({ "t": "Named", "c": { "first": { "id": 1 } } })
    );

    assert_eq!(UntaggedAction::One(line(1, "mon")).identity(), json!({ "id": 1 }));
    assert_eq!(UntaggedAction::Two(line(1, "mon"), Venue::Nse).identity(), json!([{ "id": 1 }, "nse"]));
    assert_eq!(UntaggedAction::Named { first: line(1, "mon") }.identity(), json!({ "first": { "id": 1 } }));

    let bounded =
        |day: &str| BoundedEnvelope { payload: line(1, day), items: vec![line(2, day)], maybe: Some(line(3, day)) };
    assert_eq!(bounded("mon").identity(), bounded("tue").identity());
    assert_eq!(
        bounded("mon").identity(),
        json!({ "payload": { "id": 1 }, "items": [{ "id": 2 }], "maybe": { "id": 3 } })
    );
}
