//! Pieces every console page uses: status badges, tables, the pager, live sections, the CSRF field, and
//! times in the definition's zone. Every element a test reads carries a
//! `data-test` hook.

use axum::http::StatusCode;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use maud::{DOCTYPE, Html, ToHtml, html};
use url::form_urlencoded;

use super::forms::input::FieldError;
use super::session::{CSRF_FIELD, Session};
use crate::operations::Error;
use crate::rpc::types::RunStatus;
use crate::zone::IanaZone;

/// A state in a word, as a coloured badge; `tone` is its class (`3-content.css`).
pub(crate) fn badge(tone: &str, word: &str) -> Html {
    html! { span class=(format!("badge {tone}")) { (word) } }
}

/// A run's status as a coloured badge, the word always shown; with `count`, "3 succeeded".
pub(crate) fn status_badge(status: RunStatus, count: Option<usize>) -> Html {
    let text = count.map_or_else(|| status.as_str().to_owned(), |count| format!("{count} {}", status.as_str()));
    html! {
        span class=(format!("badge {}", tone(status))) data-test="status" { (text) }
    }
}

/// The colour a status shows in, as its badge's class.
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

/// A task's name for a table cell: a line may break after each underscore, so a long name wraps
/// instead of squeezing the cells beside it.
pub(crate) fn breakable(name: &str) -> Html {
    let mut parts = name.split_inclusive('_').peekable();
    html! {
        @while let Some(part) = parts.next() {
            (part)
            @if parts.peek().is_some() { wbr; }
        }
    }
}

/// `text` with each date in it on one line, where a browser would break it after a hyphen.
pub(crate) fn whole_dates(text: &str) -> Html {
    html! {
        @for (nth, word) in text.split(' ').enumerate() {
            @if nth > 0 { " " }
            @if word.get(..10).is_some_and(|start| start.parse::<Date>().is_ok()) {
                span.nowrap { (word) }
            } @else {
                (word)
            }
        }
    }
}

/// A table of rows the page writes, with the `data-test` hook `test`; or, with no rows, the
/// sentence `empty` instead.
pub(crate) fn data_table(test: &str, rows: usize, empty: &str, content: impl ToHtml) -> Html {
    html! {
        @if rows == 0 {
            p.empty data-test=(test) { (empty) }
        } @else {
            div.table-wrap {
                table data-test=(test) { (content) }
            }
        }
    }
}

/// Links through a list paged by [`CURSOR`]: back to its first page when this is a later one, and on
/// to the page after `next_cursor`. Each keeps the page's other query parameters, and has the id the
/// keyboard's `[` and `]` follow, so a page has at most one pager.
pub(crate) fn pager(address: &str, next_cursor: Option<&str>) -> Html {
    let first = query_value(address, CURSOR).is_some().then(|| with_query(address, CURSOR, None));
    let next = next_cursor.map(|cursor| with_query(address, CURSOR, Some(cursor)));
    html! {
        @if first.is_some() || next.is_some() {
            nav.pager data-test="pager" {
                @if let Some(first) = first {
                    a href=(first) id="pager-first" data-test="pager-first" { "← First page" }
                }
                @if let Some(next) = next {
                    a href=(next) id="pager-next" data-test="pager-next" { "Next page →" }
                }
            }
        }
    }
}

/// The query parameter a paged list reads its cursor from.
pub(crate) const CURSOR: &str = "cursor";

/// The part of a page that refreshes itself: as often as the reader chose in the sidebar (see
/// [`Refresh`](super::refresh::Refresh)), `live.js` fetches the same page and swaps in this section's
/// new copy by `id`. It waits while text of the section is selected, and keeps the focus of an
/// element with an `id`. The layout answers such a request with the page alone, without its frame.
/// A page has at most one, with an `id` of its own; it is also the `data-test` hook.
pub(crate) fn live(address: &str, id: &str, content: impl ToHtml) -> Html {
    html! {
        section id=(id) data-test=(id) data-live-url=(address) { (content) }
    }
}

/// What is wrong with the value of the control with the id `control`, under it. The control names it
/// in `aria-describedby` with [`error_id`], so a screen reader says it with the control.
pub(crate) fn field_error(control: &str, error: Option<FieldError>) -> Html {
    html! {
        @if let Some(error) = error {
            p.field-error id=(error_id(control)) data-test="field-error" { (error) }
        }
    }
}

/// The id of the control's [`field_error`].
pub(crate) fn error_id(control: &str) -> String {
    format!("{control}-error")
}

/// The hidden field that carries the session's CSRF token: every form that posts to the console
/// needs it, or the console refuses the post.
pub(crate) fn csrf_field(session: &Session) -> Html {
    html! {
        input type="hidden" name=(CSRF_FIELD) value=(session.csrf_token.as_str());
    }
}

/// The logo, a drum that is also a calendar page. Drawn into the page and not linked as an image, so
/// it takes the colour of the text beside it.
pub(crate) const LOGO: Html = Html::from_already_escaped_const(include_str!("assets/logo.svg"));

/// A whole page outside the console's frame, for sign-in: a heading, a sentence, and a link on.
pub(crate) fn plain_page(title: &str, message: &str, (href, label): (&str, &str)) -> Html {
    let page_title = format!("{title} · downbeat");
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (page_title) }
                link rel="icon" type="image/svg+xml" href=(super::assets::favicon_url());
                link rel="stylesheet" href=(super::assets::style_url());
            }
            body {
                main.plain {
                    div.brand { (LOGO) "downbeat" }
                    div.panel {
                        h1 data-test="heading" { (title) }
                        p data-test="message" { (message) }
                        a.button.primary href=(href) data-test="continue" { (label) }
                    }
                }
            }
        }
    }
}

/// What a page shows for an operation's refusal or failure: the answer's status, a heading, and
/// the operation's sentence. A failure of the product's rule or of the database is logged too.
pub(crate) fn failure(error: &Error) -> (StatusCode, &'static str, String) {
    let (status, heading) = match error {
        Error::Forbidden(_) => (StatusCode::FORBIDDEN, "Not allowed"),
        Error::NotFound(_) => (StatusCode::NOT_FOUND, "Not found"),
        Error::BadRequest(_) => (StatusCode::BAD_REQUEST, "Not possible"),
        Error::Conflict(_) | Error::KeyUsed => (StatusCode::CONFLICT, "Not possible now"),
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
pub(crate) fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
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

/// `text`, such as a task's name, as one segment of a path: every other character percent-encoded,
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
pub(crate) struct Clock<'a> {
    zone: &'a IanaZone,
}

impl<'a> Clock<'a> {
    pub(crate) fn new(zone: &'a IanaZone) -> Clock<'a> {
        Clock { zone }
    }

    pub(crate) fn zone(self) -> &'a IanaZone {
        self.zone
    }

    /// The date `at` falls on in the zone.
    pub(crate) fn date(self, at: Timestamp) -> Date {
        self.zone.date(at)
    }

    /// `at` as the zone's clocks show it.
    pub(crate) fn local(self, at: Timestamp) -> DateTime {
        self.zone.local(at)
    }

    /// Date and time to the second, such as "2026-12-04 10:01:05".
    pub(crate) fn full(self, at: Timestamp) -> String {
        self.zone.local(at).strftime("%Y-%m-%d %H:%M:%S").to_string()
    }

    /// As short as stays clear beside `now`: "10:01" today, "Thu 16:15" within a week either way,
    /// else "2026-11-20 16:15".
    pub(crate) fn short(self, at: Timestamp, now: Timestamp) -> String {
        self.short_on(at, self.date(now))
    }

    /// As [`short`](Clock::short), for a page about `day` rather than about today: "10:01" on
    /// `day`, "Thu 16:15" within a week of it.
    pub(crate) fn short_on(self, at: Timestamp, day: Date) -> String {
        let at = self.zone.local(at);
        let days = (at.date() - day).get_days();
        if days == 0 {
            at.strftime("%H:%M").to_string()
        } else if days.abs() < 7 {
            at.strftime("%a %H:%M").to_string()
        } else {
            at.strftime("%Y-%m-%d %H:%M").to_string()
        }
    }
}

/// A day by its name: "Today", "Wed 30" within two weeks either way, else "2026-11-20".
pub(crate) fn day_name(date: Date, today: Date) -> String {
    match (date - today).get_days().abs() {
        0 => "Today".to_owned(),
        1..=14 => date.strftime("%a %-d").to_string(),
        _ => date.to_string(),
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

/// A length of time that a page counted or averaged, as people read it: "27m", "8m 40s".
pub(crate) fn about(seconds: f64) -> String {
    #[expect(clippy::cast_possible_truncation, reason = "a run's length in seconds fits an i64")]
    let whole = duration(seconds.round() as i64);
    whole.strip_suffix(" 0s").map_or_else(|| whole.clone(), str::to_owned)
}

/// How long a run took, or has taken so far while it runs; "–" before it starts.
pub(crate) fn took(started: Option<Timestamp>, finished: Option<Timestamp>, now: Timestamp) -> String {
    match (started, finished) {
        (Some(started), Some(finished)) => duration((finished - started).as_secs()),
        (Some(started), None) => format!("{} so far", duration((now - started).as_secs())),
        (None, _) => "–".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn times_show_in_the_definitions_zone() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let clock = Clock::new(&kolkata);
        let at = utc("2026-12-04T04:31:05Z");
        assert_eq!(clock.full(at), "2026-12-04 10:01:05");
        let now = utc("2026-12-04T06:00:00Z");
        assert_eq!(clock.short(at, now), "10:01", "today");
        let earlier = utc("2026-12-03T10:45:00Z");
        assert_eq!(clock.short(earlier, now), "Thu 16:15", "this week");
        let long_ago = utc("2026-11-20T10:45:00Z");
        assert_eq!(clock.short(long_ago, now), "2026-11-20 16:15");
        let late_utc = utc("2026-12-03T20:00:00Z");
        assert_eq!(clock.short(late_utc, now), "01:30", "already the 4th in Kolkata");
        let page_day = jiff::civil::date(2026, 12, 3);
        assert_eq!(clock.short_on(earlier, page_day), "16:15", "on the page's own day");
        assert_eq!(clock.short_on(at, page_day), "Fri 10:01", "the day after the page's");
    }

    #[test]
    fn a_day_far_from_today_is_a_whole_date() {
        let day = |day| jiff::civil::date(2026, 12, day);
        assert_eq!(day_name(day(31), day(31)), "Today");
        assert_eq!([day_name(day(17), day(31)), day_name(day(31), day(17))], ["Thu 17", "Thu 31"]);
        assert_eq!(day_name(day(16), day(31)), "2026-12-16");
    }

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(372), "6m 12s");
        assert_eq!(duration(7500), "2h 5m");
        assert_eq!(duration(3 * 86_400 + 4 * 3600 + 5), "3d 4h");
        assert_eq!(duration(-3), "0s");
        assert_eq!([about(1620.2), about(519.6), about(0.2), about(7200.0)], ["27m", "8m 40s", "0s", "2h 0m"]);
    }

    #[test]
    fn a_query_parameter_is_set_or_removed_and_the_others_kept() {
        assert_eq!(with_query("/runs", CURSOR, Some("abc")), "/runs?cursor=abc");
        assert_eq!(with_query("/runs?status=failed&cursor=abc", CURSOR, Some("d e")), "/runs?status=failed&cursor=d+e");
        assert_eq!(with_query("/runs?cursor=abc&status=failed", CURSOR, None), "/runs?status=failed");
        assert_eq!(with_query("/runs?cursor=abc", CURSOR, None), "/runs");
        assert_eq!(query_value("/runs?status=failed&cursor=x%2By", CURSOR).as_deref(), Some("x+y"));
        assert_eq!(query_value("/runs", CURSOR), None);
        assert_eq!(with_query("/runs", "task", Some("a/b c&d")), "/runs?task=a%2Fb+c%26d");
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
