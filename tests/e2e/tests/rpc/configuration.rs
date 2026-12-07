//! The RPC's configuration and authentication rules: when it is on and where `DOWNBEAT_LOCAL` listens, a
//! call with no key, and the answer to a database error.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::types::{ErrorCode, StartRequest, TaskView};
use downbeat::rpc::{Client, Code, LOCAL_DEVELOPMENT_KEY, Request};
use serde_json::json;
use support::rpc::{local_rpc, refusal};
use support::{App, Database, SOON};

/// The address `DOWNBEAT_LOCAL` listens on when given none.
const LOCAL_DEFAULT: &str = "127.0.0.1:7400";

fn accepts_connections(address: &str) -> bool {
    std::net::TcpStream::connect_timeout(&address.parse().unwrap(), Duration::from_millis(500)).is_ok()
}

/// Waits until the server role of a process has started, by the schedules it registers at start.
async fn server_started(database: &Database) {
    support::eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state)", SOON).await;
}

#[tokio::test]
async fn the_api_is_off_without_listen_or_local_and_local_defaults_to_port_7400() {
    if std::net::TcpListener::bind(LOCAL_DEFAULT).is_err() {
        eprintln!("skipped: {LOCAL_DEFAULT} is in use by something else, so the default cannot be checked");
        return;
    }

    let database = Database::fresh().await;
    let without = App::with(&database, &["server"], ScheduleGroup::Base);
    server_started(&database).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!accepts_connections(LOCAL_DEFAULT), "a server without DOWNBEAT_LISTEN or DOWNBEAT_LOCAL listens nowhere");
    without.stop();

    let database = Database::fresh().await;
    let _local = App::with_env(&database, &["server"], ScheduleGroup::Base, &[("DOWNBEAT_LOCAL", "true")]);
    let base = format!("http://{LOCAL_DEFAULT}");
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "DOWNBEAT_LOCAL did not listen on {LOCAL_DEFAULT}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let tasks = Client::new(&base, LOCAL_DEVELOPMENT_KEY).call_as::<Vec<TaskView>>(Request::TasksList {}).await;
    assert!(tasks.is_ok_and(|tasks| !tasks.is_empty()), "the development key is trusted there");
}

/// Sends only the head of a POST that announces a body of `length` bytes, and returns the status
/// of the answer. A server that read the body before checking the key would never answer.
async fn status_before_the_body(listen: &str, length: usize) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(listen).await.unwrap();
    let head = format!(
        "POST /rpc HTTP/1.1\r\nhost: {listen}\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !answer.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer))
            .await
            .expect("the API answers without waiting for the body")
            .unwrap();
        assert!(read > 0, "the connection closed without an answer");
        answer.extend_from_slice(&buffer[..read]);
    }
    let text = String::from_utf8_lossy(&answer);
    text.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_call_with_no_key_is_unauthorized_whatever_the_size_of_its_body() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let listen = rpc.base.trim_start_matches("http://");
    let (status, answer) = rpc.post(r#"{"jsonrpc":"2.0","id":1,"method":"tasks.list"}"#, None).await;
    assert_eq!(status, 401, "{answer}");
    assert_eq!(answer["error"]["data"]["code"], "unauthenticated", "{answer}");
    for length in [300 * 1024, 64 << 20] {
        assert_eq!(status_before_the_body(listen, length).await, 401, "a body of {length} bytes announced");
    }
}

/// 14.12: a call that fails on the database (here a missing table) answers `internal`.
#[tokio::test]
async fn a_database_error_is_answered_as_internal() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    sqlx::query("ALTER TABLE downbeat.run RENAME TO run_gone").execute(&database.pool).await.unwrap();
    let start = Request::TasksStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": "x" })),
        idempotency_key: None,
        preview: false,
    };
    let refused = rpc.refused(start).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Internal)), "{refused}");
}
