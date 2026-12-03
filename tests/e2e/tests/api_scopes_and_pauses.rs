//! The control API's endpoint rules: which scope each action needs, what a token limited to
//! jobs may pause, what a pause must say, the pauses resource and the pauses the lists show, and the
//! version header on every answer.

use crate::support;

use downbeat_api::{PrivateKey, Scope};
use downbeat_client::types::{
    BackfillRequest, BackfillView, OverrideChange, OverrideRequest, OverrideView, Page, StartResponse,
};
use serde_json::{Value, json};
use support::{Database, SOON, Signer, finished, with_api_at, with_callers};
use uuid::Uuid;

async fn status_of(signer: &Signer, method: &str, path: &str, body: &Value) -> u16 {
    let body = if body.is_null() { Vec::new() } else { serde_json::to_vec(body).unwrap() };
    signer.send(method, path, &body).await.status().as_u16()
}

const PAUSES: [&str; 4] =
    ["/v1/pauses/job/files_dated", "/v1/pauses/queue/default", "/v1/pauses/schedule/report", "/v1/pauses/all"];

async fn changes(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_read_token_is_refused_every_operate_action() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let base = format!("http://{listen}");
    let admin = Signer::local(&base);
    let failed: StartResponse = admin.post("/v1/jobs/panics/runs", &json!({ "input": null })).await;
    let run = finished(&database.pool, failed.run_id, SOON).await;
    let before = changes(&database).await;

    let reader = Signer { scope: Scope::Read, ..Signer::local(&base) };
    let id = failed.run_id;
    let actions = [
        format!("/v1/runs/{id}/cancel"),
        format!("/v1/runs/{id}/retry"),
        format!("/v1/runs/{id}/check-now"),
        format!("/v1/chains/{}/cancel", run.chain_id),
    ];
    for path in &actions {
        assert_eq!(status_of(&reader, "POST", path, &Value::Null).await, 403, "POST {path} with a read token");
    }
    assert_eq!(changes(&database).await, before, "a refused action changed something");
}

#[tokio::test]
async fn an_operate_token_is_refused_resumes_override_removal_and_backfill_cancel() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let base = format!("http://{listen}");
    let admin = Signer::local(&base);
    let pause = json!({ "note": "maintenance", "until_resumed": true });
    for path in PAUSES {
        let _: Value = admin.put(path, &pause).await;
    }
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let off = OverrideRequest::new(["report"], day, OverrideChange::Off, "holiday");
    let _: Value = admin.post("/v1/overrides", &serde_json::to_value(off).unwrap()).await;
    let overrides = admin.get::<Page<OverrideView>>("/v1/overrides").await.items;
    let backfill = BackfillRequest::new("dated", day, day);
    let _: Value = admin.post("/v1/backfills", &serde_json::to_value(backfill).unwrap()).await;
    let backfills = admin.get::<Page<BackfillView>>("/v1/backfills").await.items;
    let before = changes(&database).await;

    let operator = Signer { scope: Scope::Operate, ..Signer::local(&base) };
    let actions = [
        ("DELETE", PAUSES[0].to_owned()),
        ("DELETE", PAUSES[1].to_owned()),
        ("DELETE", PAUSES[2].to_owned()),
        ("DELETE", PAUSES[3].to_owned()),
        ("DELETE", format!("/v1/overrides/{}", overrides[0].override_id)),
        ("POST", format!("/v1/backfills/{}/cancel", backfills[0].backfill_id)),
    ];
    for (method, path) in &actions {
        assert_eq!(
            status_of(&operator, method, path, &Value::Null).await,
            403,
            "{method} {path} with an operate token"
        );
    }
    assert_eq!(changes(&database).await, before, "a refused action changed something");
}

#[tokio::test]
async fn an_administer_token_pauses_and_resumes_everything_and_a_queue() {
    let database = Database::fresh().await;
    let key = PrivateKey::generate();
    let callers = format!(
        "audience = \"test\"\n[[caller]]\nname = \"billing\"\nkeys = [\"{}\"]\nmax_scope = \"administer\"\n",
        key.public().to_base64()
    );
    let (_app, base) = with_callers(&database, &callers).await;
    let billing = Signer { base, caller: "billing".into(), audience: "test".into(), key, scope: Scope::Administer };

    let pause = json!({ "note": "maintenance", "until_resumed": true });
    assert_eq!(status_of(&billing, "PUT", "/v1/pauses/all?preview=true", &pause).await, 200);
    assert_eq!(status_of(&billing, "PUT", "/v1/pauses/all", &pause).await, 200);
    assert_eq!(status_of(&billing, "PUT", "/v1/pauses/queue/default", &pause).await, 200);
    let listed: Page<Value> = billing.get("/v1/pauses").await;
    let kinds: Vec<&Value> = listed.items.iter().map(|item| &item["kind"]).collect();
    assert_eq!(kinds, [&json!("all"), &json!("queue")]);
    assert_eq!(status_of(&billing, "DELETE", "/v1/pauses/all", &Value::Null).await, 200);
    assert_eq!(status_of(&billing, "DELETE", "/v1/pauses/queue/default", &Value::Null).await, 200);
    let pauses: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(&database.pool).await.unwrap();
    assert_eq!(pauses, 0);
}

#[tokio::test]
async fn a_pause_with_an_empty_note_or_an_end_in_the_past_is_refused() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let admin = Signer::local(&format!("http://{listen}"));
    let past = (chrono::Utc::now() - chrono::TimeDelta::minutes(5)).to_rfc3339();
    let refused = [
        json!({ "note": "", "until_resumed": true }),
        json!({ "note": "   ", "until_resumed": true }),
        json!({ "note": "maintenance", "until": past }),
    ];
    for path in ["/v1/pauses/job/echo", "/v1/pauses/queue/default", "/v1/pauses/schedule/report", "/v1/pauses/all"] {
        for body in &refused {
            let status = status_of(&admin, "PUT", path, body).await;
            assert!((400..500).contains(&status) && status != 403, "PUT {path} {body} answered {status}");
        }
    }
    let pauses: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(&database.pool).await.unwrap();
    assert_eq!(pauses, 0);
}

#[tokio::test]
async fn pauses_are_one_resource() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let admin = Signer::local(&format!("http://{listen}"));
    let pause = json!({ "note": "maintenance", "until_resumed": true });
    let targets = ["/v1/pauses/schedule/report", "/v1/pauses/job/echo", "/v1/pauses/queue/default", "/v1/pauses/all"];

    for path in targets {
        let previewed = admin.send("PUT", &format!("{path}?preview=true"), &serde_json::to_vec(&pause).unwrap()).await;
        assert_eq!(previewed.status(), 200, "PUT {path}?preview=true");
        assert!(previewed.json::<Value>().await.unwrap()["effects"].is_array(), "PUT {path}?preview=true is a preview");
    }
    let previewed_only: Page<Value> = admin.get("/v1/pauses").await;
    assert!(previewed_only.items.is_empty(), "a preview pauses nothing");

    for path in targets {
        assert_eq!(status_of(&admin, "PUT", path, &pause).await, 200, "PUT {path}");
    }
    let first: Page<Value> = admin.get("/v1/pauses?limit=3").await;
    let cursor = first.next_cursor.clone().expect("a second page");
    let second: Page<Value> = admin.get(&format!("/v1/pauses?limit=3&cursor={cursor}")).await;
    assert_eq!(second.next_cursor, None);
    let mut every_pause: Vec<(String, String, String)> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|item| {
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            (text(&item["kind"]), text(&item["name"]), text(&item["pause"]["note"]))
        })
        .collect();
    every_pause.sort();
    let note = || "maintenance".to_owned();
    assert_eq!(
        every_pause,
        [
            ("all".to_owned(), "all".to_owned(), note()),
            ("job".to_owned(), "echo".to_owned(), note()),
            ("queue".to_owned(), "default".to_owned(), note()),
            ("schedule".to_owned(), "report".to_owned(), note()),
        ]
    );

    for path in targets {
        assert_eq!(status_of(&admin, "DELETE", &format!("{path}?preview=true"), &Value::Null).await, 200);
        assert_eq!(status_of(&admin, "DELETE", path, &Value::Null).await, 200, "DELETE {path}");
        assert_eq!(status_of(&admin, "DELETE", path, &Value::Null).await, 409, "DELETE {path} again");
    }
    let after_resuming: Page<Value> = admin.get("/v1/pauses").await;
    assert!(after_resuming.items.is_empty(), "every pause was lifted: {after_resuming:?}");
    assert_eq!(status_of(&admin, "PUT", "/v1/pauses/everything/echo", &pause).await, 400, "an unknown kind");
}

fn version_of(response: &reqwest::Response) -> Option<String> {
    response.headers().get("downbeat-api-version").map(|value| value.to_str().unwrap().to_owned())
}

#[tokio::test]
async fn every_answer_under_v1_and_every_error_carries_the_api_version() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let base = format!("http://{listen}");
    let local = Signer::local(&base);
    let expected = downbeat_api::API_VERSION.to_string();

    let mut answers = vec![
        ("read", local.send("GET", "/v1/jobs", b"").await),
        ("start", local.send("POST", "/v1/jobs/echo/runs", br#"{"input":{"text":"x"}}"#).await),
        ("unknown /v1 path", local.send("GET", "/v1/nothing-here", b"").await),
        ("unknown run", local.send("GET", &format!("/v1/runs/{}", Uuid::new_v4()), b"").await),
        ("wrong method", local.send("DELETE", "/v1/jobs", b"").await),
        ("bad input", local.send("POST", "/v1/jobs/echo/runs", br#"{"input":{"typo":1}}"#).await),
        ("body that does not parse", local.send("POST", "/v1/jobs/echo/runs", b"{not json").await),
        ("scope", Signer { scope: Scope::Read, ..Signer::local(&base) }.send("DELETE", "/v1/pauses/all", b"").await),
        ("conflict", local.send("DELETE", "/v1/pauses/all", b"").await),
    ];
    let http = reqwest::Client::new();
    answers.push(("no token", http.get(format!("{base}/v1/jobs")).send().await.unwrap()));
    answers.push(("unknown path outside /v1", http.get(format!("{base}/nothing-here")).send().await.unwrap()));
    let impostor = Signer { key: PrivateKey::generate(), ..Signer::local(&base) };
    answers.push(("bad signature", impostor.send("GET", "/v1/jobs", b"").await));

    let mut statuses = Vec::new();
    for (what, response) in &answers {
        statuses.push(response.status().as_u16());
        assert_eq!(version_of(response).as_deref(), Some(expected.as_str()), "{what} ({})", response.status());
    }
    assert!(statuses.iter().filter(|status| **status >= 400).count() >= 9, "{statuses:?}");
}

#[tokio::test]
async fn the_jobs_and_queues_lists_show_their_pauses() {
    let database = Database::fresh().await;
    let (_app, client, _) = with_api_at(&database).await;
    let held = |note: &str| downbeat_client::types::PauseRequest::new(note).until_resumed();
    client.pause(&downbeat_client::PauseTarget::Job("echo".into()), &held("job held")).send().await.unwrap();
    client.pause(&downbeat_client::PauseTarget::Queue("default".into()), &held("queue held")).send().await.unwrap();

    let jobs = client.jobs().await.unwrap();
    let queues = client.queues().await.unwrap();

    let job_note = |name: &str| {
        let job = jobs.iter().find(|job| job.name == name).unwrap();
        job.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(job_note("echo").as_deref(), Some("job held"));
    assert_eq!(job_note("panics"), None, "another job is not paused");
    assert_eq!(client.job("echo").await.unwrap().paused, jobs.iter().find(|job| job.name == "echo").unwrap().paused);
    let queue_note = |name: &str| {
        let queue = queues.iter().find(|queue| queue.name == name).unwrap();
        queue.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(queue_note("default").as_deref(), Some("queue held"));
    assert!(queues.iter().filter(|queue| queue.name != "default").all(|queue| queue.paused.is_none()), "{queues:?}");
}

// A pause's preview counts the occurrences it stops without listing them, and stops counting past
// ten thousand, so a long pause of a frequent schedule cannot exhaust the scheduler's memory.
#[tokio::test]
async fn a_year_long_pause_of_an_every_second_schedule_previews_a_capped_count() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = support::with_api_in(&database, "schedules").await;
    let admin = Signer::local(&format!("http://{listen}"));
    let until = chrono::Utc::now() + chrono::TimeDelta::days(365);
    let pause = json!({ "note": "a long break", "until": until });

    let preview: Value = admin.put("/v1/pauses/schedule/ticker?preview=true", &pause).await;

    let effect = preview["effects"][0].as_str().unwrap();
    assert!(effect.contains("more than 10,000 occurrences would not run"), "{effect}");
}
