//! The console's two static files, built into the binary: its stylesheet and htmx. Pages link to
//! them with a hash of their content in the query ([`style_url`], [`htmx_url`]), so browsers may
//! keep them for a year and still fetch a changed file at once.
//!
//! `assets/htmx.min.js` is htmx 2.0.11, unchanged: `htmx.min.js` of the GitHub release
//! <https://github.com/bigskysoftware/htmx/releases/tag/v2.0.11>, identical to
//! <https://unpkg.com/htmx.org@2.0.11/dist/htmx.min.js>, SHA-256
//! `d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717`. To upgrade, replace the file
//! with another release's and update this comment.

use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use topcoat::context::Cx;
use topcoat::router::header::{self, HeaderValue};
use topcoat::router::response::{IntoResponse, Response};
use topcoat::router::route;

const STYLE: &[u8] = include_bytes!("assets/style.css");
const HTMX: &[u8] = include_bytes!("assets/htmx.min.js");

/// A year: a changed file has another address.
const CACHE: &str = "public, max-age=31536000, immutable";

/// The stylesheet's address, naming its content.
pub(super) fn style_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/style.css", STYLE));
    &URL
}

/// htmx's address, naming its content.
pub(super) fn htmx_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/htmx.min.js", HTMX));
    &URL
}

fn versioned(path: &str, bytes: &[u8]) -> String {
    let hash = hex::encode(&Sha256::digest(bytes)[..8]);
    format!("{path}?v={hash}")
}

#[route(GET "/assets/style.css")]
pub(super) async fn style(cx: &Cx) -> topcoat::Result<Response> {
    file(cx, STYLE, "text/css; charset=utf-8")
}

#[route(GET "/assets/htmx.min.js")]
pub(super) async fn htmx(cx: &Cx) -> topcoat::Result<Response> {
    file(cx, HTMX, "text/javascript; charset=utf-8")
}

fn file(cx: &Cx, bytes: &'static [u8], content_type: &'static str) -> topcoat::Result<Response> {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static(CACHE)),
        ],
        bytes,
    )
        .into_response(cx)
}
