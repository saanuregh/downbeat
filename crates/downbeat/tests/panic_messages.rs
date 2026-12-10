//! `check` hides the panic messages of the rules it calls, and only theirs: two checks at once, as
//! `cargo test` runs them, leave every other panic's message printed. Its own test binary, because
//! the panic hook belongs to the whole process.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use downbeat::prelude::*;

#[task]
async fn ticks(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// True on every date, a millisecond later.
fn slowly_every_day(_date: NaiveDate) -> bool {
    std::thread::sleep(Duration::from_millis(1));
    true
}

/// A definition whose schedule rule is slow, so that two checks of it overlap.
fn slow_definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("slow", |pipeline| {
        pipeline.task(ticks).schedule(daily_at(time!("09:00")).on(slowly_every_day));
    });
    definition
}

#[test]
fn two_checks_at_once_leave_other_panics_printed() {
    let printed = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&printed);
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload().downcast_ref::<&str>().map_or_else(String::new, ToString::to_string);
        recorder.lock().unwrap().push(message);
    }));

    let first = std::thread::spawn(|| downbeat::testing::check(slow_definition()).map(|_| ()));
    std::thread::sleep(Duration::from_millis(100));
    let second = std::thread::spawn(|| downbeat::testing::check(slow_definition()).map(|_| ()));
    std::thread::sleep(Duration::from_millis(50));
    let during = std::thread::spawn(|| panic!("a panic during the checks"));
    assert!(during.join().is_err());
    assert!(first.join().unwrap().is_ok());
    assert!(second.join().unwrap().is_ok());

    let after = std::thread::spawn(|| panic!("a panic after the checks"));
    assert!(after.join().is_err());
    let printed = printed.lock().unwrap().clone();
    assert!(printed.contains(&"a panic during the checks".to_owned()), "{printed:?}");
    assert!(printed.contains(&"a panic after the checks".to_owned()), "{printed:?}");
}
