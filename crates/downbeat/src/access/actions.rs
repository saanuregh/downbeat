//! Mutating actions a caller can request through the console or RPC ([`Action`], [`Actions`], and
//! [`UnknownAction`]).

use std::fmt;
use std::str::FromStr;

use downbeat_client::types::AuditAction;

/// A mutating action a caller can request through the console or RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Action {
    /// Start a task or run a schedule now.
    Start,
    /// Retry a failed, cancelled or expired run.
    Retry,
    /// Cancel a single run.
    CancelRun,
    /// Cancel a run and its chain.
    CancelChain,
    /// Ask for a waiting run to be checked at once.
    CheckNow,
    /// Mark a failed run as succeeded.
    MarkSucceeded,
    /// Start a backfill.
    StartBackfill,
    /// Cancel a backfill.
    CancelBackfill,
    /// Pause a schedule, task, queue or everything.
    Pause,
    /// Resume a pause.
    Resume,
    /// Turn a dated schedule override on.
    AddOverride,
    /// Remove a dated schedule override.
    RemoveOverride,
}

impl Action {
    /// Every requestable action, in canonical order.
    pub const ALL: &'static [Action] = &[
        Action::Start,
        Action::Retry,
        Action::CancelRun,
        Action::CancelChain,
        Action::CheckNow,
        Action::MarkSucceeded,
        Action::StartBackfill,
        Action::CancelBackfill,
        Action::Pause,
        Action::Resume,
        Action::AddOverride,
        Action::RemoveOverride,
    ];

    /// The action's wire name, matching its [`AuditAction`] word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Retry => "retry",
            Action::CancelRun => "cancel_run",
            Action::CancelChain => "cancel_chain",
            Action::CheckNow => "check_now",
            Action::MarkSucceeded => "mark_succeeded",
            Action::StartBackfill => "start_backfill",
            Action::CancelBackfill => "cancel_backfill",
            Action::Pause => "pause",
            Action::Resume => "resume",
            Action::AddOverride => "add_override",
            Action::RemoveOverride => "remove_override",
        }
    }

    const fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

impl From<Action> for AuditAction {
    fn from(action: Action) -> AuditAction {
        match action {
            Action::Start => AuditAction::Start,
            Action::Retry => AuditAction::Retry,
            Action::CancelRun => AuditAction::CancelRun,
            Action::CancelChain => AuditAction::CancelChain,
            Action::CheckNow => AuditAction::CheckNow,
            Action::MarkSucceeded => AuditAction::MarkSucceeded,
            Action::StartBackfill => AuditAction::StartBackfill,
            Action::CancelBackfill => AuditAction::CancelBackfill,
            Action::Pause => AuditAction::Pause,
            Action::Resume => AuditAction::Resume,
            Action::AddOverride => AuditAction::AddOverride,
            Action::RemoveOverride => AuditAction::RemoveOverride,
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returned when parsing a string as an [`Action`] fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{word}` is not a downbeat action; expected one of `start`, `retry`, `cancel_run`, `cancel_chain`, `check_now`, \
     `mark_succeeded`, `start_backfill`, `cancel_backfill`, `pause`, `resume`, `add_override`, `remove_override`"
)]
#[non_exhaustive]
pub struct UnknownAction {
    /// The unrecognized text that was passed to [`Action::from_str`].
    pub word: String,
}

impl FromStr for Action {
    type Err = UnknownAction;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "start" => Ok(Action::Start),
            "retry" => Ok(Action::Retry),
            "cancel_run" => Ok(Action::CancelRun),
            "cancel_chain" => Ok(Action::CancelChain),
            "check_now" => Ok(Action::CheckNow),
            "mark_succeeded" => Ok(Action::MarkSucceeded),
            "start_backfill" => Ok(Action::StartBackfill),
            "cancel_backfill" => Ok(Action::CancelBackfill),
            "pause" => Ok(Action::Pause),
            "resume" => Ok(Action::Resume),
            "add_override" => Ok(Action::AddOverride),
            "remove_override" => Ok(Action::RemoveOverride),
            _ => Err(UnknownAction { word: word.to_owned() }),
        }
    }
}

/// A set of [`Action`]s.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Actions(u16);

impl Actions {
    /// The empty set of actions.
    pub const NONE: Actions = Actions(0);

    /// Every action in [`Action::ALL`].
    pub const ALL: Actions = Actions::of(Action::ALL);

    /// The set containing every action in `actions`.
    #[must_use]
    pub const fn of(actions: &[Action]) -> Actions {
        let mut bits = 0u16;
        let mut index = 0;
        while index < actions.len() {
            bits |= actions[index].bit();
            index += 1;
        }
        Actions(bits)
    }

    /// This set with `action` added.
    #[must_use]
    pub const fn with(self, action: Action) -> Actions {
        Actions(self.0 | action.bit())
    }

    /// This set with `action` removed.
    #[must_use]
    pub const fn without(self, action: Action) -> Actions {
        Actions(self.0 & !action.bit())
    }

    /// Whether `action` is in this set.
    #[must_use]
    pub const fn contains(self, action: Action) -> bool {
        self.0 & action.bit() != 0
    }

    /// The union of two action sets.
    #[must_use]
    pub const fn union(self, other: Actions) -> Actions {
        Actions(self.0 | other.0)
    }

    /// Actions in `self` that are not in `other`.
    #[must_use]
    pub const fn difference(self, other: Actions) -> Actions {
        Actions(self.0 & !other.0)
    }

    /// Whether this set has no actions.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Iterates over the actions in this set in [`Action::ALL`] order.
    pub fn iter(self) -> impl Iterator<Item = Action> {
        Action::ALL.iter().copied().filter(move |&action| self.contains(action))
    }

    pub(super) fn format_words(self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self == Actions::ALL {
            return f.write_str("every action");
        }
        let missing = Actions::ALL.difference(self);
        let missing_count = missing.0.count_ones();
        if missing_count == 1 || missing_count == 2 {
            f.write_str("every action except ")?;
            write_action_list(missing, f)
        } else {
            write_action_list(self, f)
        }
    }
}

fn write_action_list(actions: Actions, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for (index, action) in actions.iter().enumerate() {
        if index > 0 {
            f.write_str(", ")?;
        }
        f.write_str(action.as_str())?;
    }
    Ok(())
}

impl fmt::Debug for Actions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl From<Action> for Actions {
    fn from(action: Action) -> Actions {
        Actions::NONE.with(action)
    }
}

impl<const N: usize> From<[Action; N]> for Actions {
    fn from(actions: [Action; N]) -> Actions {
        Actions::of(&actions)
    }
}

impl FromIterator<Action> for Actions {
    fn from_iter<I: IntoIterator<Item = Action>>(iter: I) -> Actions {
        iter.into_iter().fold(Actions::NONE, Actions::with)
    }
}
