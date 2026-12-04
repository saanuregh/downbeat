//! Pieces every console page uses: headings, status badges, tables, the pager, live sections, the
//! CSRF field, and times in the definition's zone. Every element a test reads carries a
//! `data-test` hook.

use crate::rpc::types::RunStatus;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Tz;
use openidconnect::url::form_urlencoded;
use topcoat::Result;
use topcoat::context::Cx;
use topcoat::router::{StatusCode, request};
use topcoat::view::{Child, View, ViewExt, ViewHandle, component, view};

use super::session::{self, CSRF_FIELD};
use crate::operations::Error;

/// A page's heading and the line under it, which ends by naming the zone the page's times are in.
#[component]
pub(crate) async fn heading(cx: &Cx, title: &str, #[default] subtitle: Option<&str>) -> Result<impl View> {
    let zone = Clock::of(cx).zone_label();
    let subtitle = match subtitle {
        Some(subtitle) => format!("{subtitle} · {zone}"),
        None => zone,
    };
    Ok(view! {
        <h1 data-test="heading">(title)</h1>
        <p class="sub" data-test="subtitle">(subtitle)</p>
    })
}

/// A run's status as a coloured badge, the word always shown; with `count`, "3 succeeded".
#[component]
pub(crate) async fn status_badge(cx: &Cx, status: RunStatus, #[default] count: Option<usize>) -> Result<impl View> {
    let text = count.map_or_else(|| status.as_str().to_owned(), |count| format!("{count} {}", status.as_str()));
    Ok(view! { <span class=(format!("badge {}", tone(status))) data-test="status">(text)</span> })
}

/// The colour a status shows in: a badge's class, and `tone-<it>` on a status card.
pub(crate) fn tone(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "wait",
        RunStatus::Running => "run",
        RunStatus::Succeeded => "ok",
        RunStatus::Failed => "bad",
        RunStatus::Skipped => "skip",
        // Cancelled, expired, and a word this version does not know.
        _ => "neutral",
    }
}

/// A job's name for a table cell: a line may break after each underscore, so a long name wraps
/// instead of squeezing the cells beside it.
#[component]
pub(crate) async fn breakable(cx: &Cx, name: &str) -> Result<impl View> {
    let parts: Vec<String> = name.split_inclusive('_').map(str::to_owned).collect();
    let last = parts.len().saturating_sub(1);
    Ok(view! {
        for (index, part) in parts.into_iter().enumerate() {
            (part)
            if index < last { <wbr> }
        }
    })
}

/// A table of rows the page writes, with the `data-test` hook `test`; or, with no rows, the
/// sentence `empty` instead.
#[component]
pub(crate) async fn data_table(
    cx: &Cx,
    test: &str,
    rows: usize,
    empty: &str,
    #[default] child: Child<'_>,
) -> Result<impl View> {
    Ok(view! {
        if rows == 0 {
            <p class="empty" data-test=(test)>(empty)</p>
        } else {
            <div class="table-wrap">
                <table data-test=(test)>(child)</table>
            </div>
        }
    })
}

/// Links through a list paged by cursor: back to its first page when this is a later one, and on
/// to the page after `next_cursor`. Each keeps the page's other query parameters.
#[component]
pub(crate) async fn pager(cx: &Cx, next_cursor: Option<&str>) -> Result<impl View> {
    let here = current_address(cx);
    let later_page = query_value(&here, CURSOR).is_some();
    let first = with_query(&here, CURSOR, None);
    let next = next_cursor.map(|cursor| with_query(&here, CURSOR, Some(cursor)));
    Ok(view! {
        if later_page || next.is_some() {
            <nav class="pager" data-test="pager">
                if later_page {
                    <a href=(first) id="pager-first" data-test="pager-first">"← First page"</a>
                }
                if let Some(next) = next {
                    <a href=(next) id="pager-next" data-test="pager-next">"Next page →"</a>
                }
            </nav>
        }
    })
}

/// The query parameter a paged list reads its cursor from.
pub(crate) const CURSOR: &str = "cursor";

/// A part of a page that shows unfinished work: while `unfinished`, the browser fetches the same
/// page every five seconds and swaps in this section's new copy (`hx-select`), which stops the
/// refresh once nothing in it is unfinished. The layout answers such a request with the page
/// alone, without its frame. `id` must be unique on the page; it is also the `data-test` hook.
#[component]
pub(crate) async fn live(cx: &Cx, id: &str, unfinished: bool, #[default] child: Child<'_>) -> Result<impl View> {
    let here = current_address(cx);
    let select = format!("#{id}");
    Ok(view! {
        <section
            id=(id)
            data-test=(id)
            if unfinished {
                class="live-section"
                hx-get=(here)
                hx-trigger="every 5s"
                hx-select=(select)
                hx-swap="outerHTML"
            }
        >
            (child)
        </section>
    })
}

/// The `· live` mark beside a heading whose section refreshes itself.
#[component]
pub(crate) async fn live_mark(cx: &Cx, unfinished: bool) -> Result<impl View> {
    Ok(view! {
        if unfinished {
            <span class="live" data-test="live">" · live"</span>
        }
    })
}

/// The hidden field that carries the session's CSRF token: every form that posts to the console
/// needs it, or the console refuses the post.
#[component]
pub(crate) async fn csrf_field(cx: &Cx) -> Result<impl View> {
    let token = session::current(cx).csrf_token.clone();
    Ok(view! { <input type="hidden" name=(CSRF_FIELD) value=(token)> })
}

/// A whole page outside the console's frame, for sign-in: a heading, a sentence, and a link on.
pub(crate) async fn plain_page(cx: &Cx, title: &str, message: &str, link: Option<(&str, &str)>) -> Result<ViewHandle> {
    let page_title = format!("{title} · downbeat");
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>(page_title)</title>
                <link rel="stylesheet" href=(super::assets::style_url())>
            </head>
            <body>
                <header class="top"><span class="brand">"downbeat"</span></header>
                <main>
                    <h1 data-test="heading">(title)</h1>
                    <p class="panel" data-test="message">(message)</p>
                    if let Some((href, label)) = link {
                        <p><a class="button" href=(href)>(label)</a></p>
                    }
                </main>
            </body>
        </html>
    }
    .single()
    .await
}

/// What a page shows for an operation's refusal or failure: the answer's status, a heading, and
/// the operation's sentence. A failure of the product's rule or of the database is logged too.
pub(crate) fn failure(error: &Error) -> (StatusCode, &'static str, String) {
    let (status, heading) = match error {
        Error::NotFound(_) => (StatusCode::NOT_FOUND, "Not found"),
        Error::BadRequest(_) => (StatusCode::BAD_REQUEST, "Not possible"),
        Error::Conflict(_) => (StatusCode::CONFLICT, "Not possible now"),
        Error::BadInput(_) => (StatusCode::UNPROCESSABLE_ENTITY, "Not accepted"),
        Error::RuleFailed(_) => {
            tracing::error!(%error, "a rule of the product failed in the console");
            (StatusCode::INTERNAL_SERVER_ERROR, "A rule of the product failed")
        }
        Error::Database(source) => {
            tracing::error!(error = %source, "a database error in the console");
            (StatusCode::SERVICE_UNAVAILABLE, "The database did not answer")
        }
    };
    (status, heading, sentence(&error.to_string()))
}

/// `text` as a sentence on its own: its first letter capitalised. The operations write their
/// messages to be read after a colon, as the RPC shows them.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// The address of this request, path and query.
pub(crate) fn current_address(cx: &Cx) -> String {
    request::uri(cx).path_and_query().map_or_else(|| "/".to_owned(), |path| path.as_str().to_owned())
}

/// `address` (a path and query) with the query parameter `name` set to `value`, or removed.
pub(crate) fn with_query(address: &str, name: &str, value: Option<&str>) -> String {
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let mut kept = form_urlencoded::Serializer::new(String::new());
    for (field, old) in form_urlencoded::parse(query.as_bytes()).filter(|(field, _)| field != name) {
        kept.append_pair(&field, &old);
    }
    if let Some(value) = value {
        kept.append_pair(name, value);
    }
    let query = kept.finish();
    if query.is_empty() { path.to_owned() } else { format!("{path}?{query}") }
}

/// What a path segment keeps as written: letters, digits and the other unreserved characters of
/// RFC 3986.
/// `text`, such as a job's name, as one segment of a path: every other character percent-encoded,
/// a space as `%20` and `/` as `%2F`, so the router reads the segment back as `text`.
pub(crate) fn path_segment(text: &str) -> String {
    use std::fmt::Write as _;
    let mut segment = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            segment.push(char::from(byte));
        } else {
            let _ = write!(segment, "%{byte:02X}");
        }
    }
    segment
}

/// The value of the query parameter `name` in `address`.
fn query_value(address: &str, name: &str) -> Option<String> {
    let (_, query) = address.split_once('?')?;
    form_urlencoded::parse(query.as_bytes()).find(|(field, _)| field == name).map(|(_, value)| value.into_owned())
}

/// Shows instants in the definition's zone, the zone every schedule and date of the product is
/// written in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    zone: Tz,
}

impl Clock {
    pub(crate) fn of(cx: &Cx) -> Clock {
        Clock { zone: super::zone(cx) }
    }

    /// The date `at` falls on in the zone.
    pub(crate) fn date(self, at: DateTime<Utc>) -> NaiveDate {
        at.with_timezone(&self.zone).date_naive()
    }

    /// The label for a page's subtitle, such as "times in Asia/Kolkata".
    pub(crate) fn zone_label(self) -> String {
        format!("times in {}", self.zone.name())
    }

    /// Date and time to the second, such as "2026-12-04 10:01:05".
    pub(crate) fn full(self, at: DateTime<Utc>) -> String {
        at.with_timezone(&self.zone).format("%Y-%m-%d %H:%M:%S").to_string()
    }

    /// As short as stays clear beside `now`: "10:01" today, "Thu 16:15" within a week either way,
    /// else "2026-11-20 16:15".
    pub(crate) fn short(self, at: DateTime<Utc>, now: DateTime<Utc>) -> String {
        self.short_on(at, self.date(now))
    }

    /// As [`short`](Clock::short), for a page about `day` rather than about today: "10:01" on
    /// `day`, "Thu 16:15" within a week of it.
    pub(crate) fn short_on(self, at: DateTime<Utc>, day: NaiveDate) -> String {
        let at = at.with_timezone(&self.zone);
        let days = (at.date_naive() - day).num_days();
        if days == 0 {
            at.format("%H:%M").to_string()
        } else if days.abs() < 7 {
            format!("{} {}", at.weekday(), at.format("%H:%M"))
        } else {
            at.format("%Y-%m-%d %H:%M").to_string()
        }
    }
}

/// A length of time as people read it: "45s", "6m 12s", "2h 5m", "3d 4h".
pub(crate) fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (days, hours, minutes, rest) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{rest}s"),
        (0, 0, _) => format!("{minutes}m {rest}s"),
        (0, _, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}

/// How long a run took, or has taken so far while it runs; "–" before it starts.
pub(crate) fn took(started: Option<DateTime<Utc>>, finished: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    match (started, finished) {
        (Some(started), Some(finished)) => duration((finished - started).num_seconds()),
        (Some(started), None) => format!("{} so far", duration((now - started).num_seconds())),
        (None, _) => "–".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn kolkata() -> Clock {
        Clock { zone: chrono_tz::Asia::Kolkata }
    }

    #[test]
    fn times_show_in_the_definitions_zone() {
        let at = Utc.with_ymd_and_hms(2026, 12, 4, 4, 31, 5).unwrap();
        assert_eq!(kolkata().full(at), "2026-12-04 10:01:05");
        assert_eq!(kolkata().zone_label(), "times in Asia/Kolkata");
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 6, 0, 0).unwrap();
        assert_eq!(kolkata().short(at, now), "10:01", "today");
        let earlier = Utc.with_ymd_and_hms(2026, 12, 3, 10, 45, 0).unwrap();
        assert_eq!(kolkata().short(earlier, now), "Thu 16:15", "this week");
        let long_ago = Utc.with_ymd_and_hms(2026, 11, 20, 10, 45, 0).unwrap();
        assert_eq!(kolkata().short(long_ago, now), "2026-11-20 16:15");
        let late_utc = Utc.with_ymd_and_hms(2026, 12, 3, 20, 0, 0).unwrap();
        assert_eq!(kolkata().short(late_utc, now), "01:30", "already the 4th in Kolkata");
        let page_day = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(kolkata().short_on(earlier, page_day), "16:15", "on the page's own day");
        assert_eq!(kolkata().short_on(at, page_day), "Fri 10:01", "the day after the page's");
    }

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(372), "6m 12s");
        assert_eq!(duration(7500), "2h 5m");
        assert_eq!(duration(3 * 86_400 + 4 * 3600 + 5), "3d 4h");
        assert_eq!(duration(-3), "0s");
    }

    #[test]
    fn a_query_parameter_is_set_or_removed_and_the_others_kept() {
        assert_eq!(with_query("/runs", CURSOR, Some("abc")), "/runs?cursor=abc");
        assert_eq!(with_query("/runs?status=failed&cursor=abc", CURSOR, Some("d e")), "/runs?status=failed&cursor=d+e");
        assert_eq!(with_query("/runs?cursor=abc&status=failed", CURSOR, None), "/runs?status=failed");
        assert_eq!(with_query("/runs?cursor=abc", CURSOR, None), "/runs");
        assert_eq!(query_value("/runs?status=failed&cursor=x%2By", CURSOR).as_deref(), Some("x+y"));
        assert_eq!(query_value("/runs", CURSOR), None);
        assert_eq!(with_query("/runs", "job", Some("a/b c&d")), "/runs?job=a%2Fb+c%26d");
    }

    #[test]
    fn a_name_stays_one_path_segment() {
        assert_eq!(path_segment("daily_prices-2.v~1"), "daily_prices-2.v~1");
        assert_eq!(path_segment("night shift/eu"), "night%20shift%2Feu");
        assert_eq!(path_segment("a+b?c#d%e&f"), "a%2Bb%3Fc%23d%25e%26f");
        assert_eq!(path_segment("zürich"), "z%C3%BCrich");
    }

    #[test]
    fn a_message_reads_as_a_sentence() {
        assert_eq!(sentence("a pause needs a note"), "A pause needs a note");
        assert_eq!(sentence("`faild` is not a run status"), "`faild` is not a run status");
        assert_eq!(sentence(""), "");
    }
}
