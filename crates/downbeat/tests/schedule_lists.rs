//! `.schedules(…)` adds a list of schedules to a task, such as one per broker.

use downbeat::prelude::*;
use downbeat::testing::Schedules;
use serde_json::json;

#[task]
async fn quote(_run: Run, broker_id: u32) -> TaskResult<()> {
    let _ = broker_id;
    Ok(())
}

fn quotes(pipeline: &mut Pipeline) {
    pipeline.task(quote).schedules(
        [3, 7].map(|broker_id| daily_at(["08:00"]).named(&format!("quote_{broker_id}")).input(move |_| broker_id)),
    );
}

#[test]
fn schedules_adds_each_schedule_of_a_list() {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("quotes", quotes);
    let schedules = Schedules::of(definition).unwrap();
    assert_eq!(schedules.names(), ["quote_3", "quote_7"]);
    let inputs: Vec<_> = schedules
        .day(NaiveDate::from_ymd_opt(2026, 11, 23).unwrap())
        .unwrap()
        .into_iter()
        .map(|firing| firing.input)
        .collect();
    assert_eq!(inputs, [json!(3), json!(7)]);
}
