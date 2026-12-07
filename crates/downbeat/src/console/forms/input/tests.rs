use chrono_tz::Tz::UTC;
use serde_json::json;

use super::*;
use crate::job::FieldShape;

fn field(name: &str, type_name: &str) -> FieldShape {
    FieldShape { name: name.to_owned(), type_name: type_name.to_owned(), compared: true, ..FieldShape::default() }
}

fn shape(type_name: &str, fields: Vec<FieldShape>) -> Shape {
    Shape { type_name: type_name.to_owned(), fields }
}

// What the engine's `schema_of` writes for this shape.
fn candles() -> (Shape, Value) {
    let shape = shape(
        "CandleInput",
        vec![
            field("day", "NaiveDate"),
            field("exchange", "String"),
            field("limit", "Option<u32>"),
            FieldShape { compared: false, ..field("force", "bool") },
            field("symbols", "Vec<String>"),
            field("since", "chrono::DateTime<chrono::Utc>"),
            field("ratio", "f64"),
        ],
    );
    let schema = json!({
        "title": "CandleInput", "type": "object",
        "properties": {
            "day": { "type": "string", "format": "date" },
            "exchange": { "type": "string" },
            "limit": { "anyOf": [{ "type": "integer", "minimum": 0 }, { "type": "null" }] },
            "force": { "type": "boolean" },
            "symbols": { "type": "array", "items": { "type": "string" } },
            "since": { "type": "string", "format": "date-time" },
            "ratio": { "type": "number" },
        },
        "required": ["day", "exchange", "force", "symbols", "since", "ratio"],
    });
    (shape, schema)
}

fn last_candles() -> Value {
    json!({
        "day": "2026-11-08", "exchange": "XNYS", "limit": null, "force": true,
        "symbols": ["INFY", "TCS"], "since": "2026-11-01T00:00:00Z", "ratio": 0.5,
    })
}

/// A struct of one field, `x`, of this type and schema.
fn one(type_name: &str, schema: Value, values: &[&str]) -> Field {
    let values = values.iter().map(|value| (*value).to_owned()).collect();
    let shape = shape("One", vec![FieldShape { values, ..field("x", type_name) }]);
    let properties = Map::from_iter([("x".to_owned(), schema)]);
    fields(&shape, &json!({ "type": "object", "properties": properties }), None).remove(0)
}

fn kinds(fields: &[Field]) -> Vec<(&str, Kind, bool)> {
    fields.iter().map(|field| (field.name.as_str(), field.kind.clone(), field.required)).collect()
}

fn texts(fields: &[Field]) -> Vec<(&str, &str)> {
    fields
        .iter()
        .map(|field| match &field.current {
            Current::Text(text) => (field.name.as_str(), text.as_str()),
            other => panic!("{} is {other:?}, not text", field.name),
        })
        .collect()
}

/// The pairs a browser posts for the form as rendered: an unchecked box posts nothing, and a
/// set list posts a hidden empty pair beside its checked values.
fn posted(fields: &[Field]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for field in fields {
        match &field.current {
            Current::Text(text) if field.kind == Kind::Boolean && text != "true" => {}
            Current::Text(text) => pairs.push((field.name.clone(), text.clone())),
            Current::Picked(values) => {
                pairs.push((field.name.clone(), String::new()));
                pairs.extend(values.iter().map(|value| (field.name.clone(), value.clone())));
            }
            Current::Unset => {}
        }
    }
    pairs
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

fn names(errors: &FieldErrors) -> Vec<&str> {
    errors.0.iter().map(|(name, _)| name.as_str()).collect()
}

#[test]
fn chooses_an_editor_from_the_inputs_json_schema() {
    let (shape, schema) = candles();
    assert_eq!(
        kinds(&fields(&shape, &schema, None)),
        [
            ("day", Kind::Date, true),
            ("exchange", Kind::Text(TextKind::Plain), true),
            ("limit", Kind::Integer(IntegerRange::NotNegative), false),
            ("force", Kind::Boolean, true),
            ("symbols", Kind::Json(JsonKind::List), true),
            ("since", Kind::DateTime, true),
            ("ratio", Kind::Number, true),
        ]
    );
}

#[test]
fn reads_an_optional_field_from_its_schema_whatever_the_type_is_written_as() {
    let schema = json!({ "anyOf": [{ "type": "string", "format": "date" }, { "type": "null" }] });
    let field = one("Option < chrono::NaiveDate >", schema, &[]);
    assert_eq!((field.kind, field.required), (Kind::Date, false));
}

#[test]
fn gives_the_integer_character_and_text_types_the_engine_knows_their_editors() {
    let unsigned = json!({ "type": "integer", "minimum": 0 });
    let char_schema = json!({ "type": "string", "minLength": 1, "maxLength": 1 });
    assert_eq!(one("i128", json!({ "type": "integer" }), &[]).kind, Kind::Integer(IntegerRange::Any));
    assert_eq!(one("u128", unsigned, &[]).kind, Kind::Integer(IntegerRange::NotNegative));
    assert_eq!(one("char", char_schema, &[]).kind, Kind::Text(TextKind::Plain));
    assert_eq!(one("& str", json!({ "type": "string" }), &[]).kind, Kind::Text(TextKind::Plain));
}

#[test]
fn edits_a_nested_struct_an_unknown_type_or_a_missing_schema_as_json() {
    let nested = one("Lopsided", json!({}), &[]);
    assert_eq!((nested.kind, nested.required), (Kind::Json(JsonKind::Any), true));
    let optional = one("Option<Lopsided>", json!({ "anyOf": [{}, { "type": "null" }] }), &[]);
    assert_eq!((optional.kind, optional.required), (Kind::Json(JsonKind::Any), false));
    let (shape, _) = candles();
    let unschemed = fields(&shape, &Value::Null, None);
    assert!(unschemed.iter().all(|field| field.kind == Kind::Json(JsonKind::Any)), "{unschemed:?}");
    assert_eq!(unschemed.len(), 7);
}

#[test]
fn keeps_the_shapes_order_and_descriptions() {
    let alpha = FieldShape { description: Some("The first.".to_owned()), ..field("alpha", "i32") };
    let shape = shape("Pair", vec![field("zeta", "bool"), alpha]);
    let schema = json!({
        "type": "object",
        "properties": { "alpha": { "type": "integer" }, "zeta": { "type": "boolean" } },
    });
    let fields = fields(&shape, &schema, None);
    assert_eq!(kinds(&fields), [("zeta", Kind::Boolean, true), ("alpha", Kind::Integer(IntegerRange::Any), true)]);
    assert_eq!(fields[1].description.as_deref(), Some("The first."));
}

#[test]
fn a_shape_without_fields_has_no_form_fields() {
    let shape = Shape::named("serde_json::Value");
    assert_eq!(fields(&shape, &json!({ "title": "serde_json::Value" }), None), []);
    assert_eq!(fields(&Shape::named("()"), &Value::Null, None), []);
}

#[test]
fn is_prefilled_from_an_earlier_input_and_gives_the_same_input_back() {
    let (shape, schema) = candles();
    let last = last_candles();
    let fields = fields(&shape, &schema, Some(&last));
    assert_eq!(
        texts(&fields),
        [
            ("day", "2026-11-08"),
            ("exchange", "XNYS"),
            ("limit", ""),
            ("force", "true"),
            ("symbols", r#"["INFY","TCS"]"#),
            ("since", "2026-11-01T00:00:00Z"),
            ("ratio", "0.5"),
        ]
    );
    let mut expected = last;
    expected["since"] = json!("2026-11-01T00:00:00.000Z");
    assert_eq!(input_from_form(&fields, &posted(&fields), UTC), Ok(expected));
}

#[test]
fn starts_empty_without_an_earlier_input() {
    let (shape, schema) = candles();
    let fields = fields(&shape, &schema, None);
    assert_eq!(fields[3].current, Current::Text("false".to_owned()), "force");
    assert_eq!(fields[0].current, Current::Text(String::new()), "day");
}

#[test]
fn names_each_field_that_cannot_be_read() {
    let (shape, schema) = candles();
    let fields = fields(&shape, &schema, Some(&last_candles()));
    let mut form = posted(&fields);
    for (name, value) in &mut form {
        match name.as_str() {
            "day" => *value = "8 Nov".to_owned(),
            "limit" => *value = "1.5".to_owned(),
            "symbols" => *value = "[".to_owned(),
            "ratio" => *value = String::new(),
            _ => {}
        }
    }
    let errors = input_from_form(&fields, &form, UTC).expect_err("four fields are wrong");
    assert_eq!(names(&errors), ["day", "limit", "symbols", "ratio"]);
}

#[test]
fn the_json_box_parses_json_and_treats_an_empty_box_as_null() {
    assert_eq!(input_from_json_box(r#"{"a":1}"#).expect("valid"), json!({ "a": 1 }));
    assert_eq!(input_from_json_box("  ").expect("empty"), Value::Null);
    assert!(input_from_json_box("{").is_err(), "an open brace is not JSON");
}

fn market_day(earlier: Option<&Value>) -> Vec<Field> {
    let markets = vec!["nse".to_owned(), "bse".to_owned()];
    let market = FieldShape {
        values: markets.clone(),
        description: Some("The market whose files to read.".to_owned()),
        ..field("market", "Market")
    };
    let compare_with = FieldShape { values: markets, ..field("compare_with", "Option<Market>") };
    let shape = shape("MarketDay", vec![market, compare_with, field("at", "chrono::NaiveTime")]);
    let schema = json!({
        "type": "object",
        "properties": {
            "market": {
                "type": "string", "enum": ["nse", "bse"],
                "description": "The market whose files to read.",
            },
            "compare_with": { "anyOf": [{ "type": "string", "enum": ["nse", "bse"] }, { "type": "null" }] },
            "at": { "type": "string", "format": "time" },
        },
    });
    fields(&shape, &schema, earlier)
}

#[test]
fn is_a_choice_or_a_time_with_its_description() {
    let picked = market_day(None);
    let markets = Kind::Choice(vec!["nse".to_owned(), "bse".to_owned()]);
    assert_eq!(
        kinds(&picked),
        [("market", markets.clone(), true), ("compare_with", markets, false), ("at", Kind::Time, true)]
    );
    assert_eq!(picked[0].description.as_deref(), Some("The market whose files to read."));
    assert_eq!(picked[2].description, None);
}

#[test]
fn sends_the_picked_value_null_for_none_and_a_time_with_seconds() {
    let form = pairs(&[("market", "bse"), ("compare_with", ""), ("at", "08:15")]);
    let expected = json!({ "market": "bse", "compare_with": null, "at": "08:15:00" });
    assert_eq!(input_from_form(&market_day(None), &form, UTC), Ok(expected));
    let earlier = json!({ "market": "nse", "compare_with": null, "at": "08:15:30" });
    assert_eq!(texts(&market_day(Some(&earlier))), [("market", "nse"), ("compare_with", ""), ("at", "08:15:30")]);
}

#[test]
fn asks_for_a_choice_and_for_a_time_it_can_read() {
    let form = pairs(&[("market", ""), ("compare_with", ""), ("at", "8 o'clock")]);
    let expected = vec![("market".to_owned(), FieldError::ChooseOne), ("at".to_owned(), FieldError::Time)];
    assert_eq!(input_from_form(&market_day(None), &form, UTC), Err(FieldErrors(expected)));
}

#[test]
fn says_each_type_in_plain_words() {
    let words = |type_name: &str, schema: Value, values: &[&str]| one(type_name, schema, values).type_words();
    let date = json!({ "type": "string", "format": "date" });
    assert_eq!(words("bool", json!({ "type": "boolean" }), &[]), "yes or no");
    assert_eq!(words("u32", json!({ "type": "integer", "minimum": 0 }), &[]), "whole number, 0 or more");
    assert_eq!(words("i64", json!({ "type": "integer" }), &[]), "whole number");
    assert_eq!(words("f64", json!({ "type": "number" }), &[]), "number");
    assert_eq!(words("String", json!({ "type": "string" }), &[]), "text");
    assert_eq!(words("chrono::NaiveDate", date.clone(), &[]), "date");
    assert_eq!(words("NaiveTime", json!({ "type": "string", "format": "time" }), &[]), "time");
    assert_eq!(words("DateTime<Utc>", json!({ "type": "string", "format": "date-time" }), &[]), "date and time");
    assert_eq!(words("uuid::Uuid", json!({ "type": "string", "format": "uuid" }), &[]), "ID");
    let market = json!({ "type": "string", "enum": ["nse", "bse"] });
    assert_eq!(words("Market", market, &["nse", "bse"]), "one of 2");
    let optional_date = json!({ "anyOf": [date, { "type": "null" }] });
    assert_eq!(words("Option<NaiveDate>", optional_date, &[]), "date, optional");
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    assert_eq!(words("Vec<String>", strings, &[]), "JSON list");
    assert_eq!(words("Lopsided", json!({}), &[]), "JSON");
}

fn fetch(earlier: Option<&Value>) -> Vec<Field> {
    let segments = vec!["Equity".to_owned(), "Currency".to_owned()];
    let required = FieldShape { values: segments.clone(), list: true, ..field("segments", "Vec<Segment>") };
    let optional = FieldShape { values: segments, list: true, ..field("also", "Option<Vec<Segment>>") };
    let list = json!({ "type": "array", "items": { "type": "string", "enum": ["Equity", "Currency"] } });
    let schema = json!({
        "type": "object",
        "properties": { "segments": list, "also": { "anyOf": [list, { "type": "null" }] } },
    });
    fields(&shape("Fetch", vec![required, optional]), &schema, earlier)
}

#[test]
fn a_list_of_values_is_checkboxes_any_of_its_values() {
    let listed = fetch(None);
    let segments = Kind::Choices(vec!["Equity".to_owned(), "Currency".to_owned()]);
    assert_eq!(kinds(&listed), [("segments", segments.clone(), true), ("also", segments, false)]);
    assert_eq!(listed[0].type_words(), "any of 2");
    assert_eq!(listed[1].type_words(), "any of 2, optional");
}

#[test]
fn sends_the_checked_values_in_their_order_and_an_empty_list_for_none_checked() {
    let listed = fetch(None);
    let form = pairs(&[("segments", ""), ("segments", "Currency"), ("segments", "Equity"), ("also", "")]);
    assert_eq!(input_from_form(&listed, &form, UTC), Ok(json!({ "segments": ["Equity", "Currency"], "also": [] })));
    assert_eq!(input_from_form(&listed, &[], UTC), Ok(json!({ "segments": [], "also": null })));
}

#[test]
fn gives_back_null_and_an_empty_list_as_they_were() {
    for also in [Value::Null, json!([])] {
        let earlier = json!({ "segments": ["Equity"], "also": also });
        let listed = fetch(Some(&earlier));
        assert_eq!(input_from_form(&listed, &posted(&listed), UTC), Ok(earlier), "also: {also}");
    }
}

#[test]
fn reads_one_value_written_alone_as_a_list_of_it() {
    let listed = fetch(Some(&json!({ "segments": "Equity", "also": null })));
    let expected = json!({ "segments": ["Equity"], "also": null });
    assert_eq!(input_from_form(&listed, &posted(&listed), UTC), Ok(expected));
}

#[test]
fn keeps_an_earlier_value_that_is_no_longer_listed_after_the_listed_ones() {
    let listed = fetch(Some(&json!({ "segments": ["Old", "Equity"], "also": null })));
    let expected = json!({ "segments": ["Equity", "Old"], "also": null });
    assert_eq!(input_from_form(&listed, &posted(&listed), UTC), Ok(expected));
}

#[test]
fn an_unchecked_box_is_false_and_a_missing_text_is_empty() {
    let shape = shape("Flags", vec![field("force", "bool"), field("note", "String"), field("count", "u32")]);
    let schema = json!({
        "type": "object",
        "properties": {
            "force": { "type": "boolean" }, "note": { "type": "string" }, "count": { "type": "integer" },
        },
    });
    let fields = fields(&shape, &schema, None);
    let expected = json!({ "force": false, "note": "", "count": 7 });
    assert_eq!(input_from_form(&fields, &pairs(&[("count", " 7 ")]), UTC), Ok(expected));
    let missing = input_from_form(&fields, &[], UTC).expect_err("count is required");
    assert_eq!(missing.of("count"), Some(FieldError::Required));
}

#[test]
fn reads_numbers_texts_and_date_times_as_posted() {
    let read = |kind: Kind, text: &str| read_text(&kind, true, text, UTC);
    assert_eq!(read(Kind::Number, "3"), Ok(json!(3)));
    assert_eq!(read(Kind::Number, "1e3"), Ok(json!(1000.0)));
    assert_eq!(read(Kind::Number, "inf"), Err(FieldError::Number));
    assert_eq!(read(Kind::Integer(IntegerRange::Any), "-12"), Ok(json!(-12)));
    assert_eq!(read(Kind::Integer(IntegerRange::Any), "+1"), Err(FieldError::WholeNumber));
    assert_eq!(read(Kind::Text(TextKind::Plain), "  spaced "), Ok(json!("  spaced ")));
    assert_eq!(read(Kind::Date, "2026-02-30"), Err(FieldError::Date));
    assert_eq!(read(Kind::DateTime, "2026-11-20T08:00"), Ok(json!("2026-11-20T08:00:00.000Z")));
    assert_eq!(read(Kind::DateTime, "2026-11-20T08:00:00+05:30"), Ok(json!("2026-11-20T02:30:00.000Z")));
    assert_eq!(read(Kind::Time, "8:15"), Err(FieldError::Time));
    assert_eq!(FieldError::Time.to_string(), "A time as HH:MM.");
}

#[test]
fn reads_a_date_time_without_an_offset_in_the_definitions_zone() {
    let kolkata = chrono_tz::Asia::Kolkata;
    let read = |text: &str| read_text(&Kind::DateTime, true, text, kolkata);
    assert_eq!(read("2026-11-20T08:00"), Ok(json!("2026-11-20T02:30:00.000Z")), "08:00 in Kolkata");
    assert_eq!(read("2026-11-20T08:00:30"), Ok(json!("2026-11-20T02:30:30.000Z")));
    assert_eq!(read("2026-11-20T08:00:00Z"), Ok(json!("2026-11-20T08:00:00.000Z")), "an offset wins");
    let new_york = chrono_tz::America::New_York;
    let skipped = read_text(&Kind::DateTime, true, "2026-03-08T02:30", new_york);
    assert_eq!(
        skipped,
        Err(FieldError::Skipped(super::super::SkippedTime)),
        "02:30 does not exist on the day clocks go forward"
    );
}

#[test]
fn shows_an_earlier_date_time_as_wall_time_in_the_zone_and_reads_it_back() {
    let kolkata = chrono_tz::Asia::Kolkata;
    let shown = local_date_time("2026-11-01T00:00:00Z", kolkata);
    assert_eq!(shown, "2026-11-01T05:30:00");
    assert_eq!(read_text(&Kind::DateTime, true, &shown, kolkata), Ok(json!("2026-11-01T00:00:00.000Z")));
    assert_eq!(local_date_time("not a time", kolkata), "not a time");
}

#[test]
fn refills_the_form_with_what_was_posted() {
    let (shape, schema) = candles();
    let mut fields = fields(&shape, &schema, Some(&last_candles()));
    refill(&mut fields, &pairs(&[("day", "8 Nov"), ("symbols", "[")]));
    assert_eq!(fields[0].current, Current::Text("8 Nov".to_owned()), "day");
    assert_eq!(fields[3].current, Current::Text("false".to_owned()), "force, not posted, is unchecked");
    assert_eq!(fields[4].current, Current::Text("[".to_owned()), "symbols");
}
