//! A task function takes `run: Run` only when it uses it: the signature says what the function
//! needs.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[derive(Debug, Clone, Default)]
struct Rates {
    per_unit: u32,
}

#[task]
async fn tally(count: u32) -> TaskResult<u32> {
    Ok(count + 1)
}

#[task]
async fn dated_tally(date: ForDate, count: u32, rates: &Rates) -> TaskResult<String> {
    Ok(format!("{date}: {}", count * rates.per_unit))
}

fn tallies(pipeline: &mut Pipeline<Rates>) {
    pipeline.task(tally);
    pipeline.task(dated_tally);
}

#[tokio::test]
async fn a_task_without_run_is_called_with_what_it_takes() {
    assert_eq!(tally.test(&TestRun::new(tally), 2).await, Outcome::Succeeded(3));
    let run = TestRun::new(dated_tally).for_date(date!("2030-01-07")).with_state(Rates { per_unit: 5 });
    assert_eq!(dated_tally.test(&run, 3).await, Outcome::Succeeded("2030-01-07: 15".to_owned()));

    let mut definition = Definition::with_state("UTC", || async { Ok::<_, String>(Rates { per_unit: 1 }) });
    definition = definition.pipeline("tallies", tallies);
    downbeat::testing::check(definition).unwrap();
}
