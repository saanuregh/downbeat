//! Tasks for the measurements at scale (`tests/e2e/tests/measure_at_scale.rs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

use crate::Number;

/// How many schedules `on_many_schedules` gets, each every minute, in the `measured` environment
/// only. A pipeline is a plain function, so it reads this; it is 0 except in the schedule measurement.
pub static MEASURED_SCHEDULES: AtomicUsize = AtomicUsize::new(0);

/// How many schedules `on_slow_schedules` gets, each every second, in the `measured` environment
/// only, each taking 30 ms to work out its input, so firing them all takes over a second. It is 0
/// except in the test that a firing pass ends.
pub static SLOW_SCHEDULES: AtomicUsize = AtomicUsize::new(0);

/// A distinct `n` makes each run its own work, so none waits for another's turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Hold {
    pub seconds: u64,
    pub n: i64,
}

/// Holds its slot for a while, under the default five-minute timeout.
#[task]
pub async fn holds(_run: Run, input: Hold) -> TaskResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

#[task]
pub async fn on_many_schedules(_run: Run, input: Number) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

#[task]
pub async fn on_slow_schedules(_run: Run, input: Number) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

pub fn measured_tasks(pipeline: &mut Pipeline) {
    pipeline.task(holds);
    let mut scheduled = pipeline.task(on_many_schedules);
    for index in 0..MEASURED_SCHEDULES.load(Ordering::Relaxed) {
        // A distinct input per schedule, so their runs are not joined as the same work.
        let n = i64::try_from(index).unwrap_or(i64::MAX);
        scheduled = scheduled.schedule(
            every(1.minutes())
                .named(&format!("every_minute_{index}"))
                .in_environments(["measured"])
                .input(move |_| Number { n }),
        );
    }
    let mut slow = pipeline.task(on_slow_schedules);
    for index in 0..SLOW_SCHEDULES.load(Ordering::Relaxed) {
        let n = i64::try_from(index).unwrap_or(i64::MAX);
        slow = slow.schedule(
            every(1.seconds()).named(&format!("slow_every_second_{index}")).in_environments(["measured"]).input(
                move |_| {
                    std::thread::sleep(Duration::from_millis(30));
                    Number { n }
                },
            ),
        );
    }
}
