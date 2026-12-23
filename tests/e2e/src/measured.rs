//! Tasks for the measurements at scale (`tests/e2e/tests/measure_at_scale.rs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{AppState, Number, ScheduleGroup};

/// How many schedules `on_many_schedules` gets, each every minute, in the `Measured` schedule group
/// only. The pipeline reads this; it is 0 except in the schedule measurement.
pub static MEASURED_SCHEDULES: AtomicUsize = AtomicUsize::new(0);

/// How many schedules `on_many_schedules` gets, each every second, in the `Measured` schedule group
/// only, beside the every-minute ones. It is 0 except in the calendar measurement.
pub static MEASURED_EVERY_SECOND: AtomicUsize = AtomicUsize::new(0);

/// How many schedules `on_slow_schedules` gets, each every second, in the `Measured` schedule group
/// only. Firing one calls its `.on` rule, [`slowly_every_day`], for each date it plans and each
/// occurrence it decides, so firing them all takes over a second. It is 0 except in the test that a
/// firing pass ends.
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

/// True on every date, 250 ms later.
fn slowly_every_day(_date: Date) -> bool {
    std::thread::sleep(Duration::from_millis(250));
    true
}

pub fn measured_tasks(pipeline: &mut Pipeline<AppState>, group: ScheduleGroup) {
    const MEASURED: &[ScheduleGroup] = &[ScheduleGroup::Measured];
    pipeline.task(holds);
    let mut scheduled = pipeline.task(on_many_schedules);
    for index in 0..MEASURED_SCHEDULES.load(Ordering::Relaxed) {
        // A distinct input per schedule, so their runs are not joined as the same work.
        let n = i64::try_from(index).unwrap_or(i64::MAX);
        scheduled = scheduled.schedule(
            group.when_in(MEASURED, every(1.minutes()).label(format!("every_minute_{index}")).with_input(Number { n })),
        );
    }
    for index in 0..MEASURED_EVERY_SECOND.load(Ordering::Relaxed) {
        // Inputs after the every-minute schedules' own.
        let n = -1 - i64::try_from(index).unwrap_or(i64::MAX - 1);
        scheduled = scheduled.schedule(
            group.when_in(MEASURED, every(1.seconds()).label(format!("every_second_{index}")).with_input(Number { n })),
        );
    }
    let mut slow = pipeline.task(on_slow_schedules);
    for index in 0..SLOW_SCHEDULES.load(Ordering::Relaxed) {
        let n = i64::try_from(index).unwrap_or(i64::MAX);
        slow = slow.schedule(
            group.when_in(
                MEASURED,
                every(1.seconds())
                    .label(format!("slow_every_second_{index}"))
                    .with_input(Number { n })
                    .on(slowly_every_day),
            ),
        );
    }
}
