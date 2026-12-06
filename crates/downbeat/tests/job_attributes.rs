//! Attributes on a job function stay on the function, docs go on the handle, and `cfg` removes
//! every generated item.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

/// Doubles a number.
#[job]
#[inline]
#[must_use = "a job's result is its output"]
async fn double(_run: Run, value: u32) -> JobResult<u32> {
    Ok(value * 2)
}

/// Replaced by `double`.
#[job]
#[deprecated = "use double"]
async fn old_double(_run: Run, value: u32) -> JobResult<u32> {
    Ok(value * 2)
}

#[tokio::test]
#[expect(deprecated, reason = "the handle carries the deprecation, so naming it warns")]
async fn a_deprecated_job_warns_where_its_handle_is_used() {
    assert_eq!(old_double.test(&TestRun::new(), 2).await, Outcome::Succeeded(4));
}

// `#[cfg]` after `#[job]`, so the macro sees it rather than the compiler removing the function first.
#[job]
#[cfg(any())]
async fn never_compiled(_run: Run) -> JobResult<()> {
    compile_error!("a job behind a false cfg is removed with all its generated items")
}

#[tokio::test]
async fn attributes_stay_on_the_function() {
    let outcome = double.test(&TestRun::new(), 21).await;
    assert_eq!(outcome, Outcome::Succeeded(42));
}

#[test]
fn a_disabled_job_is_not_registered() {
    let names: Vec<_> = downbeat::__private::inventory::iter::<downbeat::__private::CompiledJob>
        .into_iter()
        .map(|registered| registered.name)
        .collect();
    assert!(names.contains(&"double"));
    assert!(!names.contains(&"never_compiled"));
}

/// The environments a job written with a constant exists in.
const NOT_PRODUCTION: &[&str] = &["staging", "dev"];

#[job(environments = ["production"])]
async fn backs_up(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(environments = NOT_PRODUCTION)]
async fn cleans_up(_run: Run) -> JobResult<()> {
    Ok(())
}

#[expect(deprecated, reason = "naming the deprecated job in its pipeline warns")]
fn every_job(pipeline: &mut Pipeline) {
    pipeline.job(double);
    pipeline.job(old_double);
    pipeline.job(backs_up).schedule(daily_at(["02:00"]));
    pipeline.job(cleans_up);
}

#[test]
fn the_snapshot_names_the_environments_a_job_exists_in() {
    let mut definition = Definition::new("UTC");
    definition.environments(["production", "staging", "dev"]);
    definition.pipeline("all", every_job);
    let snapshot = downbeat::testing::snapshot(definition).unwrap();
    assert!(
        snapshot.contains("  backs_up\n    schedule: UTC daily at 02:00, in production\n    in production\n"),
        "{snapshot}"
    );
    assert!(
        snapshot.contains("  cleans_up\n    started only by people and programs\n    in staging, dev\n"),
        "{snapshot}"
    );
}
