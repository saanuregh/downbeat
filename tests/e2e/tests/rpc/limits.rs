//! The RPC's limits on what a caller may send: the body size, and an idempotency key that belongs
//! to one caller and task.

use crate::support;

use downbeat::rpc::types::Started;
use downbeat::rpc::{Client, Request};
use serde_json::json;
use support::Database;
use support::rpc::{input, keyed_rpc, keyed_rpc_with_api_keys, new_key};

#[tokio::test]
async fn a_body_over_256_kib_is_too_large() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tasks.start",
        "params": { "name": "echo", "request": { "input": { "text": "x".repeat(300 * 1024) } } },
    });

    let (status, answer) = rpc.post_as_caller(&call.to_string()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["error"]["code"], -32_600, "{answer}");
    assert_eq!(answer["error"]["data"]["code"], "too_large", "{answer}");
}

// Rule 14.16: an idempotency key belongs to one caller and task.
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
            let request = Request::TasksStart {
                name: task.into(),
                request: input(json!({ "text": "x" })).even_if_queued(),
                idempotency_key: Some("shared".into()),
                preview: false,
            };
            client.call_as::<Started>(request).await.unwrap()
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
    let error = client.call(Request::TasksList {}).await.expect_err("a 307 redirect must not be followed");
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
        let error = client.call(Request::TasksList {}).await.expect_err("a >16 MiB response must be refused");
        assert!(
            matches!(error, downbeat::rpc::Error::NotAnAnswer { status: 200, source: None }),
            "chunked={chunked}: expected NotAnAnswer(200, None), got {error:?}"
        );
        let _ = server.await;
    }
}
