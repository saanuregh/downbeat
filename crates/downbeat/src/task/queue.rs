//! [`Queue`]: the lane a task's runs wait in, named once as a const so a typo does not compile.

use std::fmt;

/// The queue a task's runs wait in. A worker serves the queues `DOWNBEAT_QUEUES` names.
///
/// Name each queue once, as a const, and give the const to the tasks that use it:
///
/// ```
/// use downbeat::prelude::*;
///
/// const HEAVY: Queue = Queue::named("heavy");
///
/// #[task]
/// async fn build_candles(_run: Run) -> TaskResult<()> {
///     Ok(())
/// }
///
/// fn nightly(pipeline: &mut Pipeline) {
///     pipeline.task(build_candles).queue(HEAVY).schedule(daily_at(time!("02:00")));
/// }
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Queue(&'static str);

impl Queue {
    /// `default`, the queue of a task that names none.
    pub const DEFAULT: Queue = Queue("default");

    /// The queue of this name: ASCII letters, digits, `_` and `-`, at least one. In a const, a
    /// name with any other character, such as a space, a comma or `=`, is a compile error.
    ///
    /// # Panics
    ///
    /// When the name is empty or has another character, which in a const is a compile error.
    #[must_use]
    pub const fn named(name: &'static str) -> Queue {
        assert!(!name.is_empty(), "a queue name has at least one character");
        assert!(is_name(name), "a queue name has only ASCII letters, digits, `_` and `-`");
        Queue(name)
    }

    /// The queue's name, as `DOWNBEAT_QUEUES`, the console and the API write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

/// Whether `name` is a name the engine stores and people type: ASCII letters, digits, `_` and `-`,
/// at least one. The one rule for queue names ([`Queue::named`] and `DOWNBEAT_QUEUES`), task names
/// and schedule names, so each can be written on a command line, in a URL and in a list such as
/// `DOWNBEAT_QUEUES` without quoting.
pub(crate) const fn is_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-') {
            return false;
        }
        index += 1;
    }
    true
}

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

impl fmt::Display for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::Queue;

    #[test]
    fn a_queue_name_is_letters_digits_underscores_and_hyphens() {
        assert_eq!(Queue::named("heavy_io-2").name(), "heavy_io-2");
        assert_eq!(Queue::DEFAULT.name(), "default");
        for bad in ["", "heavy work", "a,b", "a=1", "é"] {
            assert!(std::panic::catch_unwind(|| Queue::named(bad)).is_err(), "{bad:?}");
        }
    }
}
