//! Errors the console returns to its screens, in the control API's shape.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use downbeat_api::types::{ApiError, ErrorCode};
use downbeat_api::with_defaults;

#[derive(Debug)]
pub(crate) struct ApiFailure {
    status: StatusCode,
    code: ErrorCode,
    message: String,
}

impl ApiFailure {
    fn new(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> ApiFailure {
        ApiFailure { status, code, message: message.into() }
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> ApiFailure {
        ApiFailure::new(StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized, message)
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> ApiFailure {
        ApiFailure::new(StatusCode::FORBIDDEN, ErrorCode::Forbidden, message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> ApiFailure {
        ApiFailure::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, message)
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> ApiFailure {
        ApiFailure::new(StatusCode::BAD_GATEWAY, ErrorCode::SchedulerUnreachable, message)
    }

    pub(crate) fn internal(message: impl Into<String>) -> ApiFailure {
        ApiFailure::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, message)
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        (self.status, Json(with_defaults!(ApiError { error: self.code, message: self.message }))).into_response()
    }
}
