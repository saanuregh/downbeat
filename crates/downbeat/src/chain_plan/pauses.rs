//! How far the pauses in a plan reach. A run is made only once those before it have gone on, and so once every
//! pause that held them is over: a pause holds the first run it comes to, and none after that.

use jiff::Timestamp;

use crate::rpc::types::ActivePause;

/// The pauses that are over by the time a run is made, as they held one before it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Over {
    surely: Vec<ActivePause>,
    /// They held a run that may never be made.
    perhaps: Vec<ActivePause>,
}

impl Over {
    /// Adds the pauses of a run made before, `surely` or perhaps.
    pub(super) fn add(&mut self, pauses: &[ActivePause], surely: bool) {
        let over = if surely { &mut self.surely } else { &mut self.perhaps };
        for pause in pauses {
            if !over.contains(pause) {
                over.push(pause.clone());
            }
        }
    }

    /// Which of a task's `pauses` holds its run, made at `now` or later, and whether it surely does. Of several
    /// it is the one that lasts longest.
    pub(super) fn holding<'p>(&self, pauses: &'p [ActivePause], now: Timestamp) -> Option<(&'p ActivePause, bool)> {
        let holding = pauses.iter().rev().filter_map(|pause| Some((pause, self.holds(pause, now)?)));
        holding.max_by_key(|(pause, surely)| (*surely, pause.pause.until.unwrap_or(Timestamp::MAX)))
    }

    /// Whether `pause` surely holds a run made at `now` or later; `None` when it is over by then.
    fn holds(&self, pause: &ActivePause, now: Timestamp) -> Option<bool> {
        let until = pause.pause.until;
        // One that ends by itself is over with any that lasts longer, and perhaps with one that someone must end.
        let ends_by = |over: &ActivePause| over == pause || until.is_some_and(|at| over.pause.until >= Some(at));
        let may_end_by = |over: &ActivePause| ends_by(over) || (until.is_some() && over.pause.until.is_none());
        if until.is_some_and(|at| at <= now) || self.surely.iter().any(ends_by) {
            return None;
        }
        Some(!self.surely.iter().chain(&self.perhaps).any(may_end_by))
    }
}
