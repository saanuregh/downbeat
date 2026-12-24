//! Posted HTML forms: their fields, the shared preview-then-confirm flow of every action
//! ([`action`]), and a form built from a task's input or output shape ([`input`], [`shape_form`]).

pub(crate) mod action;
pub(crate) use crate::input_fields as input;
pub(crate) mod shape_form;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use url::form_urlencoded;

use super::Console;
#[cfg(test)]
pub(crate) use crate::input_fields::SkippedTime;
pub(crate) use crate::input_fields::{parse_date, wall_time, wall_time_in_zone};

/// Maximum POST form body size (2 MiB).
const MAX_FORM_BODY: usize = 2 * 1024 * 1024;

/// A posted form's fields, in order, a name repeated once per value (as a group of checkboxes
/// posts). A handler takes it as its body extractor: `async fn page(ctx: PageCtx, fields: Fields)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fields(Vec<(String, String)>);

impl Fields {
    pub(crate) fn parse(bytes: &[u8]) -> Fields {
        Fields(form_urlencoded::parse(bytes).map(|(name, value)| (name.into_owned(), value.into_owned())).collect())
    }

    pub(crate) async fn read(body: Body) -> Result<Fields, (StatusCode, &'static str)> {
        let bytes = to_bytes(body, MAX_FORM_BODY)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "the posted form is too large"))?;
        let fields = Fields::parse(&bytes);
        if fields.0.iter().any(|(name, value)| name.contains('\0') || value.contains('\0')) {
            return Err((StatusCode::BAD_REQUEST, "a form field holds a NUL character, which cannot be stored"));
        }
        Ok(fields)
    }

    /// Ensures `name` has a value, appending `default()` when absent so a preview can mint an
    /// idempotency key without embedding random tokens on the source page.
    pub(crate) fn with_default(mut self, name: &str, default: impl FnOnce() -> String) -> Fields {
        if self.get(name).is_none() {
            self.0.push((name.to_owned(), default()));
        }
        self
    }

    /// The first value of the field `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// Every value of the field `name`, in order.
    pub(crate) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0.iter().filter(move |(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// Every field, in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

impl FromRequest<Arc<Console>> for Fields {
    type Rejection = (StatusCode, &'static str);

    async fn from_request(mut request: Request, _state: &Arc<Console>) -> Result<Self, Self::Rejection> {
        if let Some(fields) = request.extensions_mut().remove::<Fields>() {
            return Ok(fields);
        }
        Fields::read(request.into_body()).await
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::StatusCode;
    use jiff::Timestamp;

    use super::{Fields, SkippedTime, wall_time, wall_time_in_zone};
    use crate::zone::IanaZone;

    #[test]
    fn a_wall_time_is_read_in_the_zone_refusing_a_skipped_one_and_taking_the_earlier_repeated_one() {
        let london = IanaZone::parse("Europe/London").unwrap();
        let read = |text: &str| wall_time_in_zone(wall_time(text).unwrap(), &london);
        assert_eq!(read("2030-03-31T01:30"), Err(SkippedTime), "the clocks go forward at 01:00");
        assert_eq!(read("2030-10-27T01:30"), Ok("2030-10-27T00:30:00Z".parse::<Timestamp>().unwrap()));
        assert_eq!(read("2030-07-01T12:00"), Ok("2030-07-01T11:00:00Z".parse::<Timestamp>().unwrap()));
    }

    #[test]
    fn fields_keep_their_order_and_every_value() {
        let fields = Fields::parse(b"task=daily+prices&tag=a&csrf=x%2By&tag=b&empty=");
        assert_eq!(fields.get("task"), Some("daily prices"));
        assert_eq!(fields.get("csrf"), Some("x+y"));
        assert_eq!(fields.all("tag").collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(fields.get("empty"), Some(""));
        assert_eq!(fields.get("missing"), None);
        assert_eq!(fields.iter().count(), 5);
    }

    #[tokio::test]
    async fn fields_read_rejects_nul_bytes() {
        let err = Fields::read(Body::from("note=bad%00value")).await.unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        let ok = Fields::read(Body::from("note=clean")).await.unwrap();
        assert_eq!(ok.get("note"), Some("clean"));
    }
}
