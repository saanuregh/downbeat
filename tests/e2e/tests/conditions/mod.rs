//! Conditions: `accepts`, needs, `if_changed` and a schedule's `.unless_already_done()`, the order they are
//! checked in, and `ignore_conditions`.

mod accepts;
mod if_changed;
mod needs;
mod unless_already_done;
