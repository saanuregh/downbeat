//! What the start form reads from a task: its description, each input field's description and the
//! values an enum field can take, in the shape and the JSON Schema.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use scraper::Selector;
use serde_json::json;
use support::rpc::local_rpc_in;
use support::{Database, local_console};

#[tokio::test]
async fn a_task_publishes_its_doc_comments_and_an_enum_fields_values() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let task = rpc.task("reads_a_market").await;
    assert_eq!(
        task.description.as_deref(),
        Some("Reads one market's files.\n\nEach market publishes at its own time.")
    );
    assert_eq!(
        task.input_shape["fields"],
        json!([
            {
                "name": "market",
                "type_name": "Market",
                "compared": true,
                "values": ["nse", "bse", "MCX"],
                "description": "The market whose files to read.",
            },
            {
                "name": "compare_with",
                "type_name": "Option<Market>",
                "compared": true,
                "values": ["nse", "bse", "MCX"],
                "description": "Another market to compare with.",
            },
            {
                "name": "holidays_of",
                "type_name": "Vec<Market>",
                "compared": true,
                "values": ["nse", "bse", "MCX"],
                "list": true,
                "description": "Markets whose holidays count too.",
            },
        ])
    );
    assert_eq!(task.input_schema["properties"]["market"]["enum"], json!(["nse", "bse", "MCX"]));
    assert_eq!(
        rpc.task("expected_often").await.description.as_deref(),
        Some("Expected to succeed every two seconds, so a test sees it fall overdue quickly.")
    );
    assert_eq!(rpc.task("takes_lopsided").await.description, None);
}

#[tokio::test]
async fn choices_fields_render_as_accessible_fieldset_with_wrapped_checkboxes() {
    let database = Database::fresh().await;
    let (_app, console) = local_console(&database).await;

    let form = console.page("/tasks/reads_a_market/start").await;
    assert!(
        form.attribute(r#"label[for="input-holidays_of"]"#, "for").is_none(),
        "no dangling label[for] for a checkbox group"
    );
    assert_eq!(form.attribute("fieldset.choices", "id").as_deref(), Some("input-holidays_of"));
    assert_eq!(form.attribute("fieldset.choices", "aria-invalid"), None, "fieldset carries no aria-invalid");
    let legend = Selector::parse("fieldset.choices#input-holidays_of > legend").unwrap();
    let legend_text: String = form.html.select(&legend).next().expect("choices fieldset has a legend").text().collect();
    assert!(legend_text.starts_with("holidays_of"), "{legend_text:?}");

    let labels = Selector::parse("fieldset.choices#input-holidays_of > label.choice").unwrap();
    let checkboxes =
        Selector::parse(r#"input[type="checkbox"][name="input.holidays_of"][data-test="input-holidays_of"]"#).unwrap();
    let choices: Vec<(String, String)> = form
        .html
        .select(&labels)
        .map(|label| {
            let input = label.select(&checkboxes).next().expect("label.choice wraps its checkbox");
            let value = input.value().attr("value").unwrap().to_owned();
            let text = label.text().collect::<String>().trim().to_owned();
            (value, text)
        })
        .collect();
    assert_eq!(
        choices,
        [
            ("nse".to_owned(), "nse".to_owned()),
            ("bse".to_owned(), "bse".to_owned()),
            ("MCX".to_owned(), "MCX".to_owned()),
        ]
    );
    let hint = Selector::parse("fieldset.choices#input-holidays_of > p.hint").unwrap();
    let hint_text: String = form.html.select(&hint).next().expect("hint sits inside fieldset").text().collect();
    assert_eq!(hint_text.trim(), "Markets whose holidays count too.");

    // Refilling after another field's validation error preserves the picked choices and hidden sentinel.
    let refilled = console
        .preview("/tasks/reads_a_market/start", &[("input.holidays_of", "nse"), ("input.holidays_of", "MCX")])
        .await;
    assert_eq!(refilled.status, 422);
    assert_eq!(refilled.attribute("fieldset.choices#input-holidays_of", "aria-invalid"), None);
    assert_eq!(
        refilled
            .attribute(
                r#"fieldset.choices#input-holidays_of > input[type="hidden"][name="input.holidays_of"]"#,
                "value"
            )
            .as_deref(),
        Some(""),
        "picked choices keep the empty hidden sentinel"
    );
    let checked =
        Selector::parse(r#"fieldset.choices#input-holidays_of > label.choice > input[type="checkbox"][checked]"#)
            .unwrap();
    let checked_values: Vec<String> =
        refilled.html.select(&checked).map(|el| el.value().attr("value").unwrap().to_owned()).collect();
    assert_eq!(checked_values, ["nse", "MCX"]);

    let preview = console
        .preview(
            "/tasks/reads_a_market/start",
            &[("input.market", "nse"), ("input.holidays_of", "nse"), ("input.holidays_of", "MCX")],
        )
        .await;
    assert_eq!(preview.status, 200, "{}", preview.html.html());
}
