//! What the client does with its process's environment, each in a process of its own: this test
//! binary again, running only `one_call`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

use downbeat::rpc::{Client, methods};

const URL: &str = "E2E_CLIENT_URL";

/// Makes one call and prints how it ended. Run by the tests below.
#[tokio::test]
#[ignore = "run by the other tests here"]
async fn one_call() {
    let Ok(url) = std::env::var(URL) else { return };
    let answer = Client::new(&url, "the key").call(methods::TasksList {}).await;
    println!("ANSWER {answer:?}");
}

fn call_with(url: &str, env: &[(&str, &str)]) -> String {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "rpc::client_environment::one_call", "--ignored", "--nocapture"]);
    for name in ["NO_PROXY", "no_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        command.env_remove(name);
    }
    let output = command.env(URL, url).envs(env.iter().copied()).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{text}\n{}", String::from_utf8_lossy(&output.stderr));
    text
}

#[test]
fn a_call_to_this_machine_never_goes_through_a_proxy() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    // Nothing listens on port 1, so the call fails at once.
    let answer = call_with("http://127.0.0.1:1", &[("http_proxy", &proxy_url), ("HTTP_PROXY", &proxy_url)]);
    assert!(answer.contains("ANSWER Err(Unreachable("), "{answer}");
    assert_eq!(proxy.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "the proxy was called");
}

#[test]
fn a_machine_without_ca_certificates_still_makes_calls() {
    let empty = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-certificates");
    std::fs::create_dir_all(&empty).unwrap();
    let none = [("SSL_CERT_FILE", "/dev/null"), ("SSL_CERT_DIR", empty.to_str().unwrap())];
    // Over HTTPS the server is not trusted. This one is never asked to prove itself.
    let answer = call_with("https://127.0.0.1:1", &none);
    assert!(answer.contains("ANSWER Err(Unreachable("), "{answer}");

    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let request = std::thread::spawn(move || {
        let (mut call, _) = server.accept().unwrap();
        let mut start = [0; 9];
        call.read_exact(&mut start).unwrap();
        call.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
        // The rest is read, so closing does not reset the answer.
        let _ = call.set_read_timeout(Some(std::time::Duration::from_millis(500)));
        let _ = call.read_to_end(&mut Vec::new());
        start
    });
    let answer = call_with(&url, &none);
    assert!(answer.contains("ANSWER Err(NotAnAnswer { status: 503"), "{answer}");
    assert_eq!(&request.join().unwrap(), b"POST /rpc");
}
