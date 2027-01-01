//! An occurrence whose run was retried: the calendar shows and counts it as its latest retry, once that
//! did the work or may still do it.

use crate::support;

use downbeat::rpc::types::{CalendarEntry, RunStatus, ScheduleDayState, SkippedBecause};
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff_sqlx::ToSqlx;
use support::rpc::{Rpc, local_rpc_without_worker};
use support::schedules::{
    assert_each_day_tallies_its_occurrences, occurrences, schedule_days, seed_occurrence, seed_retry,
};
use support::{Database, utc_at, utc_date};
use uuid::Uuid;

/// `report` fires at 09:00 and 17:00; its day was yesterday, so both are past.
struct Yesterday {
    database: Database,
    rpc: Rpc,
    date: Date,
}

impl Yesterday {
    async fn new() -> Yesterday {
        let database = Database::fresh().await;
        let rpc = local_rpc_without_worker(&database).await;
        Yesterday { database, rpc, date: utc_date(Timestamp::now()).yesterday().unwrap() }
    }

    fn at(&self, hour: i8) -> Timestamp {
        utc_at(self.date, Time::new(hour, 0, 0, 0).unwrap())
    }

    async fn occurrence(&self, hour: i8, status: RunStatus) -> Uuid {
        seed_occurrence(&self.database.pool, "report", "report", self.at(hour), status).await
    }

    async fn retry(&self, of: Uuid, actor: &str, status: RunStatus) -> Uuid {
        seed_retry(&self.database.pool, of, actor, status).await
    }

    /// The occurrence at `hour` asked for work and made no run, because of the run `of`.
    async fn makes_no_run(&self, hour: i8, of: Uuid, because: &str) {
        sqlx::query(
            "INSERT INTO downbeat.occurrence_without_run (schedule, due_at, run_id, recorded_at, skipped_because)
             VALUES ('report', $1, $2, $1, $3)
             ON CONFLICT (schedule, due_at) DO UPDATE SET run_id = $2, skipped_because = $3",
        )
        .bind(self.at(hour).to_sqlx())
        .bind(of)
        .bind(because)
        .execute(&self.database.pool)
        .await
        .unwrap();
    }

    /// `report`'s 09:00 and 17:00, once each day's counts were checked against its list.
    async fn entries(&self) -> [CalendarEntry; 2] {
        assert_each_day_tallies_its_occurrences(&self.rpc, self.date, &["report"]).await;
        occurrences(&self.rpc, self.date, Some("report")).await.try_into().unwrap()
    }
}

/// The run an entry shows, its status, and who retried it.
fn shown(entry: &CalendarEntry) -> (Uuid, RunStatus, Option<&str>) {
    let run = entry.run.as_ref().unwrap_or_else(|| panic!("a run: {entry:?}"));
    (run.run_id, run.status, entry.retried_by.as_deref())
}

#[tokio::test]
async fn a_retried_occurrence_shows_and_counts_as_its_latest_retry() {
    let day = Yesterday::new().await;
    let morning = day.occurrence(9, RunStatus::Failed).await;
    let evening = day.occurrence(17, RunStatus::Failed).await;
    let failed_again = day.retry(morning, "asha@example.com", RunStatus::Failed).await;
    assert_eq!(shown(&day.entries().await[0]), (failed_again, RunStatus::Failed, Some("asha@example.com")));

    // The retry of a retry is in the same chain; the last to finish is the one shown.
    let fixed = day.retry(failed_again, "ravi@example.com", RunStatus::Succeeded).await;
    let entries = day.entries().await;
    assert_eq!(shown(&entries[0]), (fixed, RunStatus::Succeeded, Some("ravi@example.com")));
    assert_eq!(shown(&entries[1]), (evening, RunStatus::Failed, None), "the other occurrence was not retried");

    // Through the real call, with no worker to run it: a retry under way is not a failure.
    let queued = day.rpc.retry(evening).await.unwrap();
    let entries = day.entries().await;
    let (run, status, by) = shown(&entries[1]);
    assert_eq!((run, status, by.is_some()), (queued, RunStatus::Queued, true), "{entries:?}");
    let days = schedule_days(&day.rpc, day.date, 200).await;
    let report = days.iter().find(|day| day.schedule == "report").unwrap();
    let ScheduleDayState::Runs { outcomes, .. } = &report.day else { panic!("{report:?}") };
    assert!(outcomes.iter().all(|outcome| outcome.status != RunStatus::Failed), "none is failed now: {outcomes:?}");
}

#[tokio::test]
async fn a_retry_that_did_no_work_hides_no_failure() {
    for no_work in [RunStatus::Cancelled, RunStatus::Expired, RunStatus::Skipped] {
        let day = Yesterday::new().await;
        let failed = day.occurrence(9, RunStatus::Failed).await;
        let expired = day.occurrence(17, RunStatus::Expired).await;
        day.retry(failed, "asha@example.com", no_work).await;
        let done = day.retry(expired, "asha@example.com", RunStatus::Succeeded).await;
        day.retry(done, "asha@example.com", no_work).await;

        let entries = day.entries().await;
        assert_eq!(shown(&entries[0]), (failed, RunStatus::Failed, None), "{no_work}");
        assert_eq!(shown(&entries[1]), (done, RunStatus::Succeeded, Some("asha@example.com")), "{no_work}");
    }
}

#[tokio::test]
async fn an_occurrence_that_did_its_work_is_not_followed() {
    let day = Yesterday::new().await;
    let succeeded = day.occurrence(9, RunStatus::Succeeded).await;
    let skipped = day.occurrence(17, RunStatus::Skipped).await;
    day.retry(succeeded, "asha@example.com", RunStatus::Failed).await;
    day.retry(skipped, "asha@example.com", RunStatus::Failed).await;

    let entries = day.entries().await;
    assert_eq!(shown(&entries[0]), (succeeded, RunStatus::Succeeded, None));
    assert_eq!(shown(&entries[1]), (skipped, RunStatus::Skipped, None));
}

/// One that was skipped because a task it needs was not done has its work left, so a retry says what became of it.
#[tokio::test]
async fn an_occurrence_skipped_for_a_need_is_followed_to_its_retry() {
    let day = Yesterday::new().await;
    let skipped = day.occurrence(9, RunStatus::Skipped).await;
    let for_a_need = "UPDATE downbeat.run SET skipped_because = 'need_not_met' WHERE run_id = $1";
    support::sql(&day.database, for_a_need, skipped).await;
    let entry = &day.entries().await[0];
    assert_eq!(shown(entry), (skipped, RunStatus::Skipped, None));
    assert_eq!(entry.run.as_ref().unwrap().skipped_because, Some(SkippedBecause::NeedNotMet));

    let queued = day.rpc.retry(skipped).await.unwrap();
    let entry = &day.entries().await[0];
    assert_eq!((shown(entry).0, shown(entry).1), (queued, RunStatus::Queued));
    assert_eq!(entry.run.as_ref().unwrap().skipped_because, None);
}

/// An occurrence that joined a run became what that run did, its retry included, at the retry's own time,
/// but not a run before it. One that found its work done names a run that is another occurrence's, whose
/// retries are not its own.
#[tokio::test]
async fn an_occurrence_that_joined_a_run_follows_its_retry() {
    let day = Yesterday::new().await;
    let first = day.occurrence(9, RunStatus::Failed).await;
    let second = day.retry(first, "asha@example.com", RunStatus::Failed).await;
    day.makes_no_run(17, second, "joined").await;
    let entries = day.entries().await;
    assert_eq!(shown(&entries[0]), (second, RunStatus::Failed, Some("asha@example.com")));
    assert_eq!(shown(&entries[1]), (second, RunStatus::Failed, None), "it joined the retry, which nobody retried");

    let third = day.retry(second, "ravi@example.com", RunStatus::Succeeded).await;
    for entry in day.entries().await {
        assert_eq!(shown(&entry), (third, RunStatus::Succeeded, Some("ravi@example.com")));
    }

    day.makes_no_run(17, first, "already_done").await;
    assert_eq!(shown(&day.entries().await[1]), (first, RunStatus::Skipped, None));
}
