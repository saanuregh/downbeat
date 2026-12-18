//! Conditions: `accepts`, needs, task waits, a link's `.when_changed()` and a schedule's `.unless_already_done()`,
//! the order they are checked in, and `ignore_conditions`.

mod accepts;
mod needs;
mod task_waits;
mod unless_already_done;
mod when_changed;
