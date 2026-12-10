//! What a link hands over: a child that takes no input follows a parent with an output, a join or
//! a `.when` without a `.map` to `()`, while a `.map` still adapts.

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

#[task]
async fn names_rows(_run: Run, _count: u32) -> TaskResult<String> {
    Ok("rows".into())
}

#[task]
async fn archives(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn alerts(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn audits(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn has_rows(count: &u32) -> bool {
    *count > 0
}

fn both_have_rows((count, name): &(u32, String)) -> bool {
    *count > 0 && !name.is_empty()
}

#[allow(clippy::needless_pass_by_value, reason = "a .map function takes what the parents handed over by value")]
fn forget(_count: u32) {}

fn rows(pipeline: &mut Pipeline) {
    pipeline.task(counts_rows);
    pipeline.task(cleans_up).after(counts_rows);
    pipeline.task(reports).after(counts_rows.map(forget));
    pipeline.task(names_rows).after(counts_rows);
    pipeline.task(archives).after(counts_rows.when(has_rows));
    pipeline.task(alerts).after((counts_rows, names_rows));
    pipeline.task(audits).after((counts_rows, names_rows).when(both_have_rows));
}

#[test]
fn a_child_without_input_follows_a_parent_with_an_output() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("rows", rows);
    let printed = downbeat::testing::check(definition).unwrap().pipelines;
    assert!(printed.contains("  cleans_up\n    after counts_rows\n"), "{printed}");
    assert!(printed.contains("  reports\n    after counts_rows, mapped by forget\n"), "a .map still adapts: {printed}");
}

#[test]
fn a_child_without_input_follows_a_when_or_a_join_without_map() {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("rows", rows);
    let printed = downbeat::testing::check(definition).unwrap().pipelines;
    assert!(printed.contains("  archives\n    after counts_rows when has_rows\n"), "{printed}");
    assert!(printed.contains("  alerts\n    after counts_rows and names_rows\n"), "{printed}");
    assert!(printed.contains("  audits\n    after counts_rows and names_rows when both_have_rows\n"), "{printed}");
}
