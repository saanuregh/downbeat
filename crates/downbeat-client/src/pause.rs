//! What one pause holds.

use downbeat_api::types::PauseKind;

use crate::paths_and_answers::path;

/// What [`Client::pause`](crate::Client::pause) and [`Client::resume`](crate::Client::resume) act
/// on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PauseTarget {
    /// One schedule's occurrences, by the schedule's name.
    Schedule(String),
    /// Every run of one job, by the job's name.
    Job(String),
    /// Every run on one queue, by the queue's name.
    Queue(String),
    /// Every run of every job.
    All,
}

impl PauseTarget {
    /// The kind, as `GET /v1/pauses` lists it.
    pub fn kind(&self) -> PauseKind {
        match self {
            PauseTarget::Schedule(_) => PauseKind::Schedule,
            PauseTarget::Job(_) => PauseKind::Job,
            PauseTarget::Queue(_) => PauseKind::Queue,
            PauseTarget::All => PauseKind::All,
        }
    }

    /// Its path: `/v1/pauses/{kind}/{name}`, or `/v1/pauses/all`.
    pub(crate) fn path(&self) -> String {
        match self {
            PauseTarget::Schedule(name) | PauseTarget::Job(name) | PauseTarget::Queue(name) => {
                path(&["v1", "pauses", self.kind().as_str(), name])
            }
            PauseTarget::All => path(&["v1", "pauses", "all"]),
        }
    }
}
