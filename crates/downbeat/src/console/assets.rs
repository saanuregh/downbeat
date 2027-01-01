//! The console's static files, built into the binary: its stylesheet, its live-refresh script
//! (`live.js`), its keyboard script (`keys.js`), the script of its filters (`filters.js`) and its icon in
//! browser tabs (`favicon.svg`). Pages link to them with a hash of their content in the query
//! ([`style_url`], [`live_url`], [`keys_url`], [`filters_url`], [`favicon_url`]), so browsers may keep them
//! for a year and still fetch a changed file at once.

use std::sync::LazyLock;

use axum::http::{HeaderValue, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use sha2::{Digest, Sha256};

/// The stylesheet, joined from its parts in `assets/style/` in their numbered order.
const STYLE: &[u8] = concat!(
    include_str!("assets/style/1-base.css"),
    include_str!("assets/style/2-frame.css"),
    include_str!("assets/style/3-content.css"),
    include_str!("assets/style/4-forms.css"),
    include_str!("assets/style/5-calendar.css"),
    include_str!("assets/style/6-backfill.css"),
    include_str!("assets/style/7-filters.css"),
    include_str!("assets/style/8-charts.css"),
    include_str!("assets/style/9-overview.css"),
)
.as_bytes();
const LIVE: &[u8] = include_bytes!("assets/live.js");
const KEYS: &[u8] = include_bytes!("assets/keys.js");
const FILTERS: &[u8] = include_bytes!("assets/filters.js");
/// The logo in white on the light theme's `--ok` green. The colours are written out, because an
/// icon cannot read the stylesheet's tokens, and fixed, so it looks the same on every tab bar.
const FAVICON: &[u8] = include_bytes!("assets/favicon.svg");

/// A year: a changed file has another address. Only the answer at this build's own address says so:
/// in a rolling deploy an old server may be asked for a new page's file, and the browser would keep
/// the old file under the new address.
const CACHE: &str = "public, max-age=31536000, immutable";

/// The stylesheet's address, naming its content.
pub(super) fn style_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/style.css", STYLE));
    &URL
}

/// The live-refresh script's address, naming its content.
pub(super) fn live_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/live.js", LIVE));
    &URL
}

/// The keyboard script's address, naming its content.
pub(super) fn keys_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/keys.js", KEYS));
    &URL
}

/// The address of the filters' script, naming its content.
pub(super) fn filters_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/filters.js", FILTERS));
    &URL
}

/// The browser tab icon's address, naming its content.
pub(super) fn favicon_url() -> &'static str {
    static URL: LazyLock<String> = LazyLock::new(|| versioned("/assets/favicon.svg", FAVICON));
    &URL
}

fn versioned(path: &str, bytes: &[u8]) -> String {
    let hash = hex::encode(&Sha256::digest(bytes)[..8]);
    format!("{path}?v={hash}")
}

pub(super) async fn style(address: Uri) -> Response {
    file(&address, style_url(), STYLE, "text/css; charset=utf-8")
}

pub(super) async fn live(address: Uri) -> Response {
    file(&address, live_url(), LIVE, "text/javascript; charset=utf-8")
}

pub(super) async fn keys(address: Uri) -> Response {
    file(&address, keys_url(), KEYS, "text/javascript; charset=utf-8")
}

pub(super) async fn filters(address: Uri) -> Response {
    file(&address, filters_url(), FILTERS, "text/javascript; charset=utf-8")
}

pub(super) async fn favicon(address: Uri) -> Response {
    file(&address, favicon_url(), FAVICON, "image/svg+xml")
}

/// `GET /favicon.ico`: where a browser looks for the icon of an answer that links to none, such as
/// one that is not a page.
pub(super) async fn default_favicon() -> Redirect {
    Redirect::temporary(favicon_url())
}

/// The file asked for at `address`, whose address in this build is `own`.
fn file(address: &Uri, own: &str, bytes: &'static [u8], content_type: &'static str) -> Response {
    let mut response = ([(header::CONTENT_TYPE, HeaderValue::from_static(content_type))], bytes).into_response();
    if address.path_and_query().is_some_and(|asked| asked.as_str() == own) {
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    }
    response
}
