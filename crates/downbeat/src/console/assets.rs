//! The console's two static files, built into the binary: its stylesheet and htmx. Pages link to
//! them with a hash of their content in the query ([`style_url`], [`htmx_url`]), so browsers may
//! keep them for a year and still fetch a changed file at once.
//!
//! `assets/htmx.min.js` is the `htmx.min.js` of htmx's GitHub release `HTMX_VERSION`, unchanged,
//! with that release's licence (0BSD) beside it as `assets/htmx.LICENSE`. A test checks the file
//! against `HTMX_SHA256`. To upgrade, run `mise run vendor-htmx <version> <sha256>`, which
//! refuses a download with another hash and updates both constants.

use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use topcoat::context::Cx;
use topcoat::router::header::{self, HeaderValue};
use topcoat::router::response::{IntoResponse, Response};
use topcoat::router::route;

const STYLE: &[u8] = include_bytes!("assets/style.css");
const HTMX: &[u8] = include_bytes!("assets/htmx.min.js");
/// The htmx release `assets/htmx.min.js` is from.
#[cfg(test)]
const HTMX_VERSION: &str = "2.0.11";
/// The SHA-256 of that release's `htmx.min.js`, as GitHub and unpkg serve it.
#[cfg(test)]
const HTMX_SHA256: &str = "d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717";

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn htmx_is_the_release_it_says_it_is() {
        let hash = hex::encode(Sha256::digest(HTMX));
        assert_eq!(hash, HTMX_SHA256, "assets/htmx.min.js is not htmx {HTMX_VERSION}; run mise run vendor-htmx");
    }
}
