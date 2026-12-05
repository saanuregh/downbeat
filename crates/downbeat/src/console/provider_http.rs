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

impl ProviderHttp {
    pub(super) fn new() -> Result<ProviderHttp, reqwest::Error> {
        ProviderHttp::calling_within(CALL_WITHIN)
    }

    fn calling_within(timeout: Duration) -> Result<ProviderHttp, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            // Following redirects would open the console up to request forgery.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(ProviderHttp(client))
    }
}

impl<'c> AsyncHttpClient<'c> for ProviderHttp {
    type Error = HttpClientError<reqwest::Error>;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let response = self.0.execute(request.try_into().map_err(Box::new)?).await.map_err(Box::new)?;
            let (status, version, headers) = (response.status(), response.version(), response.headers().clone());
            let mut answer = HttpResponse::new(response.bytes().await.map_err(Box::new)?.to_vec());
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
        let http = ProviderHttp::calling_within(Duration::from_millis(200)).unwrap();
        let mut request = HttpRequest::new(Vec::new());
        *request.uri_mut() = url.parse().unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(10), http.call(request)).await;
        let error = answer.expect("the call ends within its timeout").expect_err("a provider that never answers");
        assert!(matches!(&error, HttpClientError::Reqwest(error) if error.is_timeout()), "{error:?}");
    }
}
