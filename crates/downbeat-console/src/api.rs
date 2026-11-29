//! The console's own API: who is signed in, and what they may do on each scheduler.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, State as Extract};
use downbeat_api::{API_VERSION, Scope};
use serde::Serialize;

use crate::State;
use crate::access::highest;
use crate::proxy::version_of;
use crate::session::Session;

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub(crate) struct Me {
    #[cfg_attr(feature = "typescript", ts(inline))]
    person: PersonView,
    csrf_token: String,
    local: bool,
    schedulers: Vec<SchedulerView>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
struct PersonView {
    email: String,
    name: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(rename = "SchedulerAccess"))]
pub(crate) struct SchedulerView {
    name: String,
    label: String,
    scope: Option<Scope>,
    reachable: bool,
    /// Null when the scheduler could not be reached.
    api_version: Option<u32>,
    /// Whether this console understands the scheduler's API version.
    supported: bool,
}

/// `GET /api/me`.
pub(crate) async fn me(Extract(state): Extract<State>, Extension(session): Extension<Arc<Session>>) -> Json<Me> {
    // Every scheduler is asked at once, so one that is down costs one timeout, not one each.
    let versions =
        futures::future::join_all(state.config.schedulers.iter().map(|scheduler| version_of(&state, scheduler))).await;
    let mut schedulers = Vec::new();
    for (scheduler, version) in state.config.schedulers.iter().zip(versions) {
        schedulers.push(SchedulerView {
            name: scheduler.name.clone(),
            label: scheduler.label.clone(),
            scope: highest(&state.config, &session.person, &scheduler.name),
            reachable: version.is_some(),
            supported: version
                .is_none_or(|version| version == API_VERSION || version.checked_add(1) == Some(API_VERSION)),
            api_version: version,
        });
    }
    Json(Me {
        person: PersonView { email: session.person.email.clone(), name: session.person.name.clone() },
        csrf_token: session.csrf_token.clone(),
        local: state.config.local,
        schedulers,
    })
}
