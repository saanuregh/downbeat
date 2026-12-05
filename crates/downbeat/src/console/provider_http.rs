//! The HTTP client the console calls the identity provider with: downbeat's own reqwest, with its
//! default TLS settings, behind the trait openidconnect calls through.

use std::future::Future;
use std::pin::Pin;

use openidconnect::{AsyncHttpClient, HttpClientError, HttpRequest, HttpResponse};

#[derive(Debug)]
pub(super) struct ProviderHttp(reqwest::Client);

impl ProviderHttp {
    pub(super) fn new() -> Result<ProviderHttp, reqwest::Error> {
        let client = reqwest::Client::builder()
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
