//! `testing::verify_snapshot` fails a test when the committed snapshot no longer matches the
//! definition, as `check --verify-snapshot` does, so `cargo test` catches a stale file.

use downbeat::prelude::*;

#[job]
async fn tidy(_run: Run) -> JobResult<()> {
    Ok(())
}

fn housekeeping(pipeline: &mut Pipeline) {
    pipeline.job(tidy).schedule(daily_at(["02:00"]));
}

fn definition() -> Definition {
    let mut definition = Definition::new();
    definition.zone("Asia/Kolkata");
    definition.pipeline("housekeeping", housekeeping);
    definition
}

fn scratch_file(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("downbeat-snapshot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn a_matching_snapshot_passes_and_a_stale_one_names_the_refresh_command() {
    let path = scratch_file("schedules.snapshot");
    std::fs::write(&path, "stale").unwrap();
    let stale = downbeat::testing::verify_snapshot(definition(), &path).unwrap_err();
    assert!(stale.to_string().contains("check --snapshot"), "{stale}");

    std::fs::write(&path, downbeat::testing::snapshot(definition()).unwrap()).unwrap();
    assert_eq!(downbeat::testing::verify_snapshot(definition(), &path), Ok(()));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_missing_snapshot_fails() {
    let missing = std::env::temp_dir().join(format!("downbeat-missing-{}.snapshot", std::process::id()));
    let error = downbeat::testing::verify_snapshot(definition(), &missing).unwrap_err();
    assert!(error.to_string().contains("downbeat-missing-"), "{error}");
}
