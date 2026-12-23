//! The HTTP client the console calls the identity provider with: downbeat's own reqwest, with its
//! default TLS settings, behind the trait openidconnect calls through.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use openidconnect::{AsyncHttpClient, HttpClientError, HttpRequest, HttpResponse};

#[derive(Debug)]
pub(super) struct ProviderHttp(reqwest::Client);

/// How long one call to the provider may take, so a provider that never answers fails start-up or
/// the sign-in instead of holding it forever.
const CALL_WITHIN: Duration = Duration::from_secs(30);

/// The largest response body the console will read from the identity provider (1 MiB).
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// Cap upfront buffer allocation from an untrusted `Content-Length` header.
const MAX_INITIAL_CAPACITY: usize = 64 * 1024;

impl ProviderHttp {
    pub(super) fn new(https_only: bool) -> Result<ProviderHttp, reqwest::Error> {
        ProviderHttp::calling_within(CALL_WITHIN, https_only)
    }

    fn calling_within(timeout: Duration, https_only: bool) -> Result<ProviderHttp, reqwest::Error> {
        let client = reqwest::Client::builder()
            .https_only(https_only)
            .timeout(timeout)
            // Following redirects would open the console up to request forgery.
            .redirect(reqwest::redirect::Policy::none());
        // Plain HTTP is for a provider on this machine only, and a proxy would read the client secret.
        let client = if https_only { client } else { client.no_proxy() };
        Ok(ProviderHttp(client.build()?))
    }
}

impl<'c> AsyncHttpClient<'c> for ProviderHttp {
    type Error = HttpClientError<reqwest::Error>;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let mut response = self.0.execute(request.try_into().map_err(Box::new)?).await.map_err(Box::new)?;
            let (status, version, headers) = (response.status(), response.version(), response.headers().clone());
            let too_large = || {
                HttpClientError::Other(format!(
                    "identity provider response exceeds the {MAX_RESPONSE_BYTES}-byte limit"
                ))
            };
            let initial = match response.content_length() {
                Some(len) if len > MAX_RESPONSE_BYTES as u64 => return Err(too_large()),
                Some(len) => usize::try_from(len).unwrap_or(0).min(MAX_INITIAL_CAPACITY),
                None => 0,
            };
            let mut body = Vec::with_capacity(initial);
            while let Some(chunk) = response.chunk().await.map_err(Box::new)? {
                if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                    return Err(too_large());
                }
                body.extend_from_slice(&chunk);
            }
            let mut answer = HttpResponse::new(body);
            *answer.status_mut() = status;
            *answer.version_mut() = version;
            *answer.headers_mut() = headers;
            Ok(answer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_provider_that_never_answers_fails_the_call() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/.well-known/openid-configuration", listener.local_addr().unwrap());
        // Accepts the connection and holds it open without a word.
        let _held = tokio::spawn(async move {
            let (_connection, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let http = ProviderHttp::calling_within(Duration::from_millis(200), false).unwrap();
        let mut request = HttpRequest::new(Vec::new());
        *request.uri_mut() = url.parse().unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(10), http.call(request)).await;
        let error = answer.expect("the call ends within its timeout").expect_err("a provider that never answers");
        assert!(matches!(&error, HttpClientError::Reqwest(error) if error.is_timeout()), "{error:?}");
    }

    #[tokio::test]
    async fn a_provider_response_over_one_mib_is_refused() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for chunked in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/.well-known/openid-configuration", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req = [0_u8; 1024];
                let _ = stream.read(&mut req).await;
                let total = 1024 * 1024 + 1;
                if chunked {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                        .await;
                    let chunk = vec![b'a'; 64 * 1024];
                    for _ in 0..17 {
                        let header = format!("{:x}\r\n", chunk.len());
                        if stream.write_all(header.as_bytes()).await.is_err()
                            || stream.write_all(&chunk).await.is_err()
                            || stream.write_all(b"\r\n").await.is_err()
                        {
                            return;
                        }
                    }
                    let _ = stream.write_all(b"0\r\n\r\n").await;
                } else {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
                    if stream.write_all(head.as_bytes()).await.is_ok() {
                        let _ = stream.write_all(&vec![b'a'; total]).await;
                    }
                }
            });

            let http = ProviderHttp::calling_within(Duration::from_secs(5), false).unwrap();
            let mut request = HttpRequest::new(Vec::new());
            *request.uri_mut() = url.parse().unwrap();
            let error = http.call(request).await.expect_err("body over 1 MiB must fail");
            assert!(matches!(error, HttpClientError::Other(_)), "chunked={chunked}: {error:?}");
            let _ = server.await;
        }
    }

    #[tokio::test]
    async fn an_https_only_client_refuses_plain_http() {
        let http = ProviderHttp::new(true).unwrap();
        let mut request = HttpRequest::new(Vec::new());
        *request.uri_mut() = "http://127.0.0.1:1/.well-known/openid-configuration".parse().unwrap();
        let error = http.call(request).await.expect_err("plain HTTP must be refused when https_only is true");
        assert!(matches!(error, HttpClientError::Reqwest(_)), "{error:?}");
    }
}
