//! What the start form reads from a task: its description, each input field's description and the
//! values an enum field can take, in the shape and the JSON Schema.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use serde_json::json;
use support::Database;
use support::rpc::local_rpc_in;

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
