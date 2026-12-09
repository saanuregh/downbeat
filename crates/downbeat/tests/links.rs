//! What a link hands over: a child that takes no input follows a parent with an output without
//! `.map(|_| ())`, while a `.map` still adapts.

use downbeat::prelude::*;

#[task]
async fn counts_rows(_run: Run) -> TaskResult<u32> {
    Ok(3)
}

#[task]
async fn cleans_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn reports(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn rows(pipeline: &mut Pipeline) {
    pipeline.task(counts_rows);
    pipeline.task(cleans_up).after(counts_rows);
    pipeline.task(reports).after(counts_rows.map(|_| ()));
}

#[test]
fn a_child_without_input_follows_a_parent_with_an_output() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("rows", rows);
    let printed = downbeat::testing::check(definition).unwrap().pipelines;
    assert!(printed.contains("  cleans_up\n    after counts_rows\n"), "{printed}");
    assert!(printed.contains("  reports\n    after counts_rows, adapted\n"), "a .map still adapts: {printed}");
}
