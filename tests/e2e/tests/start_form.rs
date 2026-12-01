//! What the start form reads from a job: its description, each input field's description and the
//! values an enum field can take, in the shape and the JSON Schema.

use crate::support;

use serde_json::json;
use support::{Database, with_api_in};

#[tokio::test]
async fn a_job_publishes_its_doc_comments_and_an_enum_fields_values() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_in(&database, "rules").await;

    let job = client.job("reads_a_market").await.unwrap();
    assert_eq!(job.description.as_deref(), Some("Reads one market's files.\n\nEach market publishes at its own time."));
    assert_eq!(
        job.input["fields"],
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
    assert_eq!(job.input_schema["properties"]["market"]["enum"], json!(["nse", "bse", "MCX"]));
    assert_eq!(
        client.job("expected_often").await.unwrap().description.as_deref(),
        Some("Expected to succeed every two seconds, so a test sees it fall overdue quickly.")
    );
    assert_eq!(client.job("takes_lopsided").await.unwrap().description, None);
}
