//! A changing request being set up, which is either sent or previewed.

use downbeat_api::types::{Done, Preview};
use reqwest::Method;
use serde::Serialize;

use crate::paths_and_answers::decode;
use crate::{Client, Error};

/// A pending change, such as a pause or a backfill: send it with [`Action::send`], or see what it
/// would do with [`Action::preview`]. `T` is what [`Action::send`] answers.
#[must_use = "an action does nothing until it is sent or previewed"]
#[derive(Debug)]
pub struct Action<T> {
    client: Client,
    method: Method,
    path: String,
    body: Result<Vec<u8>, Error>,
    /// What the scheduler's `Done` answer means for this action.
    answer: fn(Done) -> Result<T, Error>,
}

impl<T> Action<T> {
    pub(crate) fn new<B: Serialize>(
        client: &Client,
        method: Method,
        path: String,
        body: Option<&B>,
        answer: fn(Done) -> Result<T, Error>,
    ) -> Self {
        let body = match body {
            Some(body) => serde_json::to_vec(body).map_err(|error| Error::Setup(error.to_string())),
            None => Ok(Vec::new()),
        };
        Action { client: client.clone(), method, path, body, answer }
    }

    /// Makes the change.
    ///
    /// # Errors
    ///
    /// Fails when the scheduler cannot be reached, answers with an error, or leaves out a value
    /// this action answers.
    pub async fn send(self) -> Result<T, Error> {
        let body = self.body?;
        let done: Done = decode(self.client.send(self.method, &self.path, body, None).await?).await?;
        (self.answer)(done)
    }

    /// What the change would do, changing nothing.
    ///
    /// # Errors
    ///
    /// Fails when the scheduler cannot be reached or answers with an error.
    pub async fn preview(self) -> Result<Preview, Error> {
        let path = self.preview_path();
        let body = self.body?;
        decode(self.client.send(self.method, &path, body, None).await?).await
    }

    fn preview_path(&self) -> String {
        format!("{}?preview=true", self.path)
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use downbeat_api::types::{BackfillRequest, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseRequest};
    use uuid::Uuid;

    use super::*;
    use crate::PauseTarget;

    fn sent<T>(action: &Action<T>) -> (Method, String, String) {
        let body = String::from_utf8(action.body.as_ref().unwrap().clone()).unwrap();
        (action.method.clone(), action.preview_path(), body)
    }

    #[test]
    fn every_changing_method_previews_the_request_it_sends() {
        let client = Client::for_tests();
        let id = Uuid::nil();
        let run = "00000000-0000-0000-0000-000000000000";
        let date = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
        let mark = MarkSucceededRequest::new("by hand");
        let pause = PauseRequest::new("held");
        let schedule = PauseTarget::Schedule("a b".into());
        let backfill = BackfillRequest::new("nightly", date, date);
        let override_request = OverrideRequest::new(["nightly"], date, OverrideChange::Off, "closed");
        let expected = [
            (sent(&client.cancel_chain(id)), Method::POST, format!("/v1/chains/{run}/cancel"), String::new()),
            (sent(&client.cancel_run(id)), Method::POST, format!("/v1/runs/{run}/cancel"), String::new()),
            (sent(&client.retry(id)), Method::POST, format!("/v1/runs/{run}/retry"), String::new()),
            (
                sent(&client.mark_succeeded(id, &mark)),
                Method::POST,
                format!("/v1/runs/{run}/mark-succeeded"),
                json(&mark),
            ),
            (sent(&client.check_now(id)), Method::POST, format!("/v1/runs/{run}/check-now"), String::new()),
            (sent(&client.pause(&schedule, &pause)), Method::PUT, "/v1/pauses/schedule/a%20b".into(), json(&pause)),
            (sent(&client.pause(&PauseTarget::All, &pause)), Method::PUT, "/v1/pauses/all".into(), json(&pause)),
            (sent(&client.resume(&schedule)), Method::DELETE, "/v1/pauses/schedule/a%20b".into(), String::new()),
            (
                sent(&client.add_override(&override_request)),
                Method::POST,
                "/v1/overrides".into(),
                json(&override_request),
            ),
            (sent(&client.remove_override(3)), Method::DELETE, "/v1/overrides/3".into(), String::new()),
            (sent(&client.start_backfill(&backfill)), Method::POST, "/v1/backfills".into(), json(&backfill)),
            (sent(&client.cancel_backfill(4)), Method::POST, "/v1/backfills/4/cancel".into(), String::new()),
        ];
        for ((method, preview, body), want_method, want_path, want_body) in expected {
            assert_eq!(method, want_method, "{want_path}");
            assert_eq!(preview, format!("{want_path}?preview=true"));
            assert_eq!(body, want_body, "{want_path}");
        }
    }

    fn json<B: Serialize>(body: &B) -> String {
        serde_json::to_string(body).unwrap()
    }
}
