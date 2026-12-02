//! The console's access rules: the return path after sign-in, a change signed with the person's
//! highest scope, and grants, which live in the configuration file and apply on every request.

use crate::fake_provider;
use crate::support;
use crate::support::console::signed_in;

use fake_provider::{BY_DOMAIN, setup, setup_counting, setup_granting, sign_in, sign_in_returning_to};
use serde_json::{Value, json};
use support::Database;

#[tokio::test]
async fn a_return_path_with_a_backslash_is_replaced_by_the_home_page() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    let went_to = |path: &'static str| {
        let base = base.clone();
        async move { sign_in_returning_to(&base, path).await.unwrap().0 }
    };
    for path in ["/\\evil.example", "/\\\\evil.example/runs", "/runs\\..\\x"] {
        assert_eq!(went_to(path).await, "/", "{path:?}");
    }
    assert_eq!(went_to("/runs?status=failed").await, "/runs?status=failed");
}

#[tokio::test]
async fn a_change_refused_at_every_scope_tried_is_answered_403_and_logged() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto = \"asha@example.com\"\nscope = \"operate\"\n";
    let (_app, provider, console, base, requests) = setup_counting(&database, BY_DOMAIN, grants).await;
    let asha = signed_in(&provider, &base, "asha@example.com").await;

    // Ignoring conditions needs administer, which she does not hold.
    let start = reqwest::Client::new()
        .post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
        .header("cookie", &asha.0)
        .header("x-csrf-token", &asha.1)
        .json(&json!({ "input": { "text": "not hers" }, "ignore_conditions": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 403);
    let tried = requests.lock().unwrap().iter().filter(|(line, _)| line == "POST /v1/jobs/echo/runs").count();
    assert_eq!(tried, 1, "signed for operate, and not again: she holds no administer grant");
    let refused: Vec<String> = console
        .log()
        .lines()
        .filter(|line| line.contains("action=\"refused\"") && line.contains("asha@example.com"))
        .map(str::to_owned)
        .collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("path=\"/v1/jobs/echo/runs\"") && refused[0].contains("WARN"), "{}", refused[0]);
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0);
}

#[tokio::test]
async fn an_administrators_change_is_signed_once_with_their_highest_scope() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto = \"asha@example.com\"\nscope = \"administer\"\n";
    let (_app, provider, _console, base, requests) = setup_counting(&database, BY_DOMAIN, grants).await;
    let asha = signed_in(&provider, &base, "asha@example.com").await;

    // Ignoring conditions needs administer.
    let start = reqwest::Client::new()
        .post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
        .header("cookie", &asha.0)
        .header("x-csrf-token", &asha.1)
        .json(&json!({ "input": { "text": "hers" }, "ignore_conditions": true }))
        .send()
        .await
        .unwrap();
    assert!(start.status().is_success(), "{}", start.status());
    let tried = requests.lock().unwrap().iter().filter(|(line, _)| line == "POST /v1/jobs/echo/runs").count();
    assert_eq!(tried, 1, "one signed request, not one refused for operate and another for administer");
}

#[tokio::test]
async fn a_grant_in_the_configuration_gives_its_scope_and_removing_it_removes_access() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto = \"Asha@Example.com\"\nscope = \"operate\"\n";
    let (_app, provider, mut console, base) = setup_granting(&database, BY_DOMAIN, grants).await;
    let http = reqwest::Client::new();
    let scope = |cookie: String| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            let me: Value =
                http.get(format!("{base}/api/me")).header("cookie", cookie).send().await.unwrap().json().await.unwrap();
            me["schedulers"][0]["scope"].clone()
        }
    };
    let jobs = |cookie: String| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            http.get(format!("{base}/api/schedulers/test/v1/jobs"))
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    let start = |(cookie, csrf): (String, String)| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            http.post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
                .header("cookie", cookie)
                .header("x-csrf-token", csrf)
                .json(&json!({ "input": { "text": "x" } }))
                .send()
                .await
                .unwrap()
                .status()
        }
    };

    let asha = signed_in(&provider, &base, "asha@example.com").await;
    let ravi = signed_in(&provider, &base, "ravi@example.com").await;
    assert_eq!(scope(asha.0.clone()).await, "operate", "a grant to her email, in any case");
    assert_eq!(jobs(asha.0.clone()).await, 200);
    assert_eq!(start(asha.clone()).await, 201);
    assert_eq!(scope(ravi.0.clone()).await, Value::Null, "no grant names him");
    assert_eq!(jobs(ravi.0.clone()).await, 403);

    console.restart("").await;
    assert_eq!(scope(asha.0.clone()).await, Value::Null, "her session still works, but her grant is gone");
    assert_eq!(jobs(asha.0.clone()).await, 403);
    assert_eq!(start(asha.clone()).await, 403);

    console.restart("[[grant]]\nscheduler = \"test\"\nto_group = \"operators\"\nscope = \"read\"\n").await;
    assert_eq!(
        scope(asha.0.clone()).await,
        Value::Null,
        "her session kept only the groups a grant named when she signed in"
    );
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let again = sign_in(&base).await.unwrap();
    assert_eq!(scope(again.clone()).await, "read", "signed in again, she is in the operators group");
    assert_eq!(jobs(again).await, 200);
}
