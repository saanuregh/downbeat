//! How often the console's pages refresh themselves, as the reader chose in the sidebar. The choice is
//! kept in a cookie of the browser that `live.js` writes, so the page comes with it already shown.

use axum::http::HeaderMap;
use maud::{Html, html};

use super::session::read_jar;
use crate::zone::IanaZone;

/// The cookie that holds the choice, in seconds. It is no secret and allows nothing.
const COOKIE: &str = "downbeat_refresh";

/// How often a page's live section refreshes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Refresh {
    #[default]
    Off,
    TenSeconds,
    OneMinute,
    FiveMinutes,
    TenMinutes,
}

impl Refresh {
    const ALL: [Refresh; 5] =
        [Refresh::Off, Refresh::TenSeconds, Refresh::OneMinute, Refresh::FiveMinutes, Refresh::TenMinutes];

    /// The choice in the request's cookie; off without one, or with one this console does not offer.
    pub(super) fn chosen(headers: &HeaderMap) -> Refresh {
        let jar = read_jar(headers);
        let seconds = jar.get(COOKIE).and_then(|cookie| cookie.value().parse::<u32>().ok());
        Refresh::ALL.into_iter().find(|choice| Some(choice.seconds()) == seconds).unwrap_or_default()
    }

    /// The time between two refreshes; 0 for none.
    fn seconds(self) -> u32 {
        match self {
            Refresh::Off => 0,
            Refresh::TenSeconds => 10,
            Refresh::OneMinute => 60,
            Refresh::FiveMinutes => 300,
            Refresh::TenMinutes => 600,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Refresh::Off => "off",
            Refresh::TenSeconds => "10 sec",
            Refresh::OneMinute => "1 min",
            Refresh::FiveMinutes => "5 min",
            Refresh::TenMinutes => "10 min",
        }
    }

    /// The sidebar's control, the line in which `live.js` says when the page is from or why it stands still,
    /// and the zone every time of the console is in.
    pub(super) fn control(self, zone: &IanaZone) -> Html {
        html! {
            div.refresh {
                label.field.alone {
                    span { "Auto refresh" }
                    // Without `autocomplete`, some browsers show an earlier choice again on a reload.
                    select id="auto-refresh" autocomplete="off" data-refresh=(COOKIE) data-zone=(zone.name()) data-test="auto-refresh" {
                        @for choice in Refresh::ALL {
                            option value=(choice.seconds()) selected[choice == self] { (choice.label()) }
                        }
                    }
                }
                div.said data-refresh-said {}
                div.zone data-test="zone" { "Times in " (zone.name()) }
            }
        }
    }
}
