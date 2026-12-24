//! The RPC's limits on what a caller may send: the body size, an idempotency key that belongs to
//! one caller and task, and the database connections its calls may hold.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::types::Started;
use downbeat::rpc::{Client, methods};
use downbeat_e2e::{ScheduleGroup, Text, definition, shout};
use serde_json::json;
use support::rpc::{fresh_keyed_rpc, input, keyed_rpc_with_api_keys, local_rpc_with, new_key};
use support::{Database, SOON, chain_of, finished, waiting_for_a_lock};

#[tokio::test]
async fn a_body_over_256_kib_is_too_large() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (_database, rpc) = fresh_keyed_rpc().await;
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tasks.start",
        "params": { "name": "echo", "request": { "input": { "text": "x".repeat(300 * 1024) } } },
    });

    let (status, answer) = rpc.post_as_caller(&call.to_string()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["error"]["code"], -32_600, "{answer}");
    assert_eq!(answer["error"]["data"]["code"], "too_large", "{answer}");

    // Same limit and error word when the body is streamed without Content-Length (Transfer-Encoding: chunked),
    // and /rpc carries security headers.
    let addr = rpc.base.strip_prefix("http://").unwrap();
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    let body = call.to_string().into_bytes();
    let head = format!(
        "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        rpc.key
    );
    let write_task = tokio::spawn(async move {
        if writer.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        for chunk in body.chunks(16 * 1024) {
            let header = format!("{:x}\r\n", chunk.len());
            if writer.write_all(header.as_bytes()).await.is_err()
                || writer.write_all(chunk).await.is_err()
                || writer.write_all(b"\r\n").await.is_err()
            {
                return;
            }
        }
        let _ = writer.write_all(b"0\r\n\r\n").await;
    });
    let mut raw = String::new();
    match reader.read_to_string(&mut raw).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(error) => panic!("reading chunked RPC response failed: {error}"),
    }
    let _ = write_task.await;
    let (resp_headers, resp_body) = raw.split_once("\r\n\r\n").unwrap();
    let lower = resp_headers.to_ascii_lowercase();
    assert!(lower.contains("x-content-type-options: nosniff"), "{resp_headers}");
    assert!(lower.contains("cache-control: no-store"), "{resp_headers}");
    let chunked: serde_json::Value = serde_json::from_str(resp_body).unwrap();
    assert_eq!(chunked["error"]["code"], -32_600, "{chunked}");
    assert_eq!(chunked["error"]["data"]["code"], "too_large", "{chunked}");
}

// An idempotency key belongs to one caller and task.
#[tokio::test]
async fn an_idempotency_key_is_scoped_to_its_caller_and_task() {
    let database = Database::fresh().await;
    database.hold("echo").await;
    database.hold("shout").await;
    let (portal_key, portal_hash) = new_key();
    let rpc = keyed_rpc_with_api_keys(&database, &format!("portal={portal_hash}")).await;
    let portal = Client::new(&rpc.base, portal_key);
    let start = |client: &Client, task: &'static str| {
        let client = client.clone();
        async move {
            let start = methods::TasksStart {
                name: task.into(),
                request: input(json!({ "text": "x" })).even_if_queued(),
                idempotency_key: Some("shared".into()),
            };
            client.call(start).await.unwrap()
        }
    };

    let first = start(&rpc.client, "echo").await;
    let other_task = start(&rpc.client, "shout").await;
    let other_caller = start(&portal, "echo").await;
    for started in [first, other_task, other_caller] {
        assert!(!matches!(started, Started::Repeated(_)), "{started:?}");
    }
    assert_ne!(first.run_id(), other_task.run_id(), "the same key for another task starts its own run");
    assert_ne!(first.run_id(), other_caller.run_id(), "the same key under another caller starts its own run");

    let again = start(&rpc.client, "echo").await;
    assert_eq!(again, Started::Repeated(first.run_id()));
}

#[tokio::test]
async fn the_client_does_not_follow_redirects() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let target_hit = Arc::new(AtomicBool::new(false));
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    let hit_flag = Arc::clone(&target_hit);
    let _target = tokio::spawn(async move {
        if let Ok((mut stream, _)) = target_listener.accept().await {
            hit_flag.store(true, Ordering::SeqCst);
            let body = r#"{"jsonrpc":"2.0","id":1,"result":[]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let redirect_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_addr = redirect_listener.local_addr().unwrap();
    let redirect = tokio::spawn(async move {
        let (mut stream, _) = redirect_listener.accept().await.unwrap();
        let mut buf = [0_u8; 1024];
        let _ = stream.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target_addr}/rpc\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    });

    let client = Client::new(&format!("http://{redirect_addr}"), "secret-key");
    let error = client.call(methods::TasksList {}).await.expect_err("a 307 redirect must not be followed");
    assert!(
        matches!(error, downbeat::rpc::Error::NotAnAnswer { status: 307, .. }),
        "expected NotAnAnswer(307), got {error:?}"
    );
    assert!(!target_hit.load(Ordering::SeqCst), "the redirect target must never be contacted");
    let _ = redirect.await;
}

#[tokio::test]
async fn the_client_refuses_a_response_over_16_mib() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for chunked in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = [0_u8; 1024];
            let _ = stream.read(&mut req).await;
            let prefix = br#"{"jsonrpc":"2.0","id":1,"result":""#;
            let suffix = br#""}"#;
            let payload_len = 16 * 1024 * 1024 + 1;
            let total = prefix.len() + payload_len + suffix.len();
            if chunked {
                async fn write_chunk(stream: &mut tokio::net::TcpStream, data: &[u8]) -> std::io::Result<()> {
                    let head = format!("{:x}\r\n", data.len());
                    stream.write_all(head.as_bytes()).await?;
                    stream.write_all(data).await?;
                    stream.write_all(b"\r\n").await
                }

                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                if write_chunk(&mut stream, prefix).await.is_err() {
                    return;
                }
                let block = vec![b'a'; 64 * 1024];
                let mut sent = 0;
                while sent < payload_len {
                    let n = (payload_len - sent).min(block.len());
                    if write_chunk(&mut stream, &block[..n]).await.is_err() {
                        return;
                    }
                    sent += n;
                }
                let _ = write_chunk(&mut stream, suffix).await;
                let _ = stream.write_all(b"0\r\n\r\n").await;
            } else {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).await.is_err() || stream.write_all(prefix).await.is_err() {
                    return;
                }
                let block = vec![b'a'; 64 * 1024];
                let mut sent = 0;
                while sent < payload_len {
                    let n = (payload_len - sent).min(block.len());
                    if stream.write_all(&block[..n]).await.is_err() {
                        return;
                    }
                    sent += n;
                }
                let _ = stream.write_all(suffix).await;
            }
        });

        let client = Client::new(&format!("http://{addr}"), "secret-key");
        let error = client.call(methods::TasksList {}).await.expect_err("a >16 MiB response must be refused");
        assert!(
            matches!(error, downbeat::rpc::Error::NotAnAnswer { status: 200, source: None }),
            "chunked={chunked}: expected NotAnAnswer(200, None), got {error:?}"
        );
        let _ = server.await;
    }
}

// Calls that wait in the database hold only the listener's connections, so the worker still claims
// and ends runs with the engine's.
#[tokio::test]
async fn api_calls_cannot_take_the_engines_connections() {
    let database = Database::fresh().await;
    let env = [("DOWNBEAT_QUEUES", "default=1"), ("DOWNBEAT_CONNECTIONS", "2")];
    let rpc = local_rpc_with(&database, &["server", "worker"], ScheduleGroup::Base, &env).await;
    let in_app = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let held = rpc.start("echo", &Text { text: "to cancel".into() }).send().await.unwrap().run_id();
    let mut lock = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.chain WHERE chain_id = $1 FOR UPDATE")
        .bind(chain_of(&database, held).await)
        .execute(&mut *lock)
        .await
        .unwrap();

    let cancel = json!({ "jsonrpc": "2.0", "id": 1, "method": "runs.cancel", "params": { "id": held } }).to_string();
    let cancels = futures_util::future::join_all((0..8).map(|_| rpc.post_as_caller(&cancel)));
    let meanwhile = async {
        // More calls than the engine has connections now wait for the chain's lock.
        waiting_for_a_lock(&database.pool, 2).await;
        let other = in_app.start(shout, Text { text: "still runs".into() }).await.unwrap().run_id();
        let status = finished(&database.pool, other, SOON).await.status;
        lock.rollback().await.unwrap();
        status
    };
    let (answers, other) = tokio::join!(cancels, meanwhile);

    assert_eq!(other, "succeeded");
    assert!(answers.iter().all(|(status, _)| *status == 200), "{answers:?}");
    let (cancelled, refused): (Vec<_>, Vec<_>) = answers.iter().partition(|(_, answer)| answer.get("result").is_some());
    assert_eq!(cancelled.len(), 1, "{answers:?}");
    for (_, answer) in refused {
        let code = &answer["error"]["data"]["code"];
        assert!(code == "conflict" || code == "database", "{answer}");
    }
    assert_eq!(finished(&database.pool, held, SOON).await.status, "cancelled");
}

#[tokio::test]
async fn client_enforces_with_timeout_and_rejects_non_200_error_answers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Slow server holds the socket open until the client times out via `Client::with_timeout`.
    let slow = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_addr = slow.local_addr().unwrap();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let slow_server = tokio::spawn(async move {
        let (mut stream, _) = slow.accept().await.unwrap();
        let mut buf = [0_u8; 256];
        let _ = stream.read(&mut buf).await;
        let _ = release_rx.await;
    });
    let client =
        Client::new(&format!("http://{slow_addr}"), "secret-key").with_timeout(std::time::Duration::from_millis(50));
    let err = client.call(methods::TasksList {}).await.expect_err("slow server must time out");
    assert!(matches!(err, downbeat::rpc::Error::Unreachable(ref src) if src.is_timeout()), "got {err:?}");
    drop(release_tx);
    let _ = slow_server.await;

    // HTTP 500 with a JSON-RPC error body is refused as `NotAnAnswer`, not `Refused`.
    let bad = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bad_addr = bad.local_addr().unwrap();
    let bad_server = tokio::spawn(async move {
        let (mut stream, _) = bad.accept().await.unwrap();
        let mut buf = [0_u8; 512];
        let _ = stream.read(&mut buf).await;
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"gateway"}}"#;
        let reply = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
    });
    let err = Client::new(&format!("http://{bad_addr}"), "secret-key").call(methods::TasksList {}).await.unwrap_err();
    assert!(matches!(err, downbeat::rpc::Error::NotAnAnswer { status: 500, source: None }), "got {err:?}");
    let _ = bad_server.await;
}
