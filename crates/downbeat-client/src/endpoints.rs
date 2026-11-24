//! One method per endpoint of the control API, in the order of the HTTP API reference.

use chrono::NaiveDate;
use downbeat_api::JobName;
use downbeat_api::types::{
    AuditEntry, BackfillRequest, BackfillView, CalendarDay, ChainView, Done, JobView, MarkSucceededRequest,
    OverrideRequest, OverrideView, Page, PageRequest, PauseRequest, PauseView, PipelineView, Preview, QueueView,
    Report, RunView, RunsQuery, ScheduleView, StartRequest,
};
use serde::Serialize;
use uuid::Uuid;

use crate::paths_and_answers::{page_path, path};
use crate::{Client, Error, PauseKind, Start};

// Every method fails when the scheduler cannot be reached or answers with an error; that is said
// once here rather than on each.
#[allow(clippy::missing_errors_doc)]
impl Client {
    /// Every job this client may see.
    pub async fn jobs(&self) -> Result<Vec<JobView>, Error> {
        self.get("/v1/jobs").await
    }

    /// One job by name.
    pub async fn job(&self, name: &str) -> Result<JobView, Error> {
        self.get(&path(&["v1", "jobs", name])).await
    }

    /// Start a job by name, with any input that serialises to what the job takes. Set the
    /// [start options](Start) and send it with [`Start::send`]. The scheduler checks the input
    /// against the job's type and refuses one that does not fit.
    pub fn start<I: Serialize>(&self, job: &str, input: &I) -> Start {
        let request = serde_json::to_value(input)
            .map(StartRequest::new)
            .map_err(|error| Error::Setup(format!("the input for {job} does not serialise to JSON: {error}")));
        Start { client: self.clone(), job: job.to_owned(), request, key: None }
    }

    /// Start a job declared with `downbeat_api::job_name!`: the compiler checks the input type.
    pub fn start_job<J: JobName>(&self, _job: J, input: &J::Input) -> Start {
        self.start(J::NAME, input)
    }

    /// Pauses one job, queue or schedule by name.
    pub async fn pause(&self, kind: PauseKind, name: &str, request: &PauseRequest) -> Result<Done, Error> {
        self.post(&path(&["v1", kind.segment(), name, "pause"]), Some(request), None).await
    }

    /// Ends a pause of one job, queue or schedule.
    pub async fn resume(&self, kind: PauseKind, name: &str) -> Result<Done, Error> {
        self.post(&path(&["v1", kind.segment(), name, "resume"]), None::<&()>, None).await
    }

    /// Every pipeline this client may see, without their recent chains.
    pub async fn pipelines(&self) -> Result<Vec<PipelineView>, Error> {
        self.get("/v1/pipelines").await
    }

    /// One pipeline by name, with its recent chains.
    pub async fn pipeline(&self, name: &str) -> Result<PipelineView, Error> {
        self.get(&path(&["v1", "pipelines", name])).await
    }

    /// One chain by id.
    pub async fn chain(&self, id: Uuid) -> Result<ChainView, Error> {
        self.get(&path(&["v1", "chains", &id.to_string()])).await
    }

    /// Cancels everything queued or running in a chain, and creates nothing more in it.
    pub async fn cancel_chain(&self, id: Uuid) -> Result<Done, Error> {
        self.post(&path(&["v1", "chains", &id.to_string(), "cancel"]), None::<&()>, None).await
    }

    /// One page of the runs the query keeps: unfinished runs, newest first, then finished ones.
    pub async fn runs(&self, query: &RunsQuery) -> Result<Page<RunView>, Error> {
        self.get(&page_path(&["v1", "runs"], query.filters(), &query.page)).await
    }

    /// One run by id, with its detail.
    pub async fn run(&self, id: Uuid) -> Result<RunView, Error> {
        self.get(&path(&["v1", "runs", &id.to_string()])).await
    }

    /// Cancels a run: a waiting one at once, a running one at its next heartbeat.
    pub async fn cancel_run(&self, id: Uuid) -> Result<Done, Error> {
        self.run_action(id, "cancel").await
    }

    /// A new run of a finished run's job with the same input, in the same chain; answers the new
    /// run's id.
    pub async fn retry(&self, id: Uuid) -> Result<Uuid, Error> {
        named(self.run_action(id, "retry").await?.run_id, "the new run's id")
    }

    /// A new chain from this run's job with the same input; answers the new run's id.
    pub async fn restart(&self, id: Uuid) -> Result<Uuid, Error> {
        named(self.run_action(id, "restart").await?.run_id, "the new run's id")
    }

    /// Records a failed run as succeeded, with an output and a note.
    pub async fn mark_succeeded(&self, id: Uuid, request: &MarkSucceededRequest) -> Result<Done, Error> {
        self.post(&path(&["v1", "runs", &id.to_string(), "mark-succeeded"]), Some(request), None).await
    }

    /// Makes a run that is not ready, waits for a need or backs off due at once.
    pub async fn check_now(&self, id: Uuid) -> Result<Done, Error> {
        self.run_action(id, "check-now").await
    }

    /// The planned and past runs of one day.
    pub async fn calendar(&self, date: NaiveDate) -> Result<CalendarDay, Error> {
        self.get(&format!("/v1/calendar?date={date}")).await
    }

    /// Every schedule, with its next time.
    pub async fn schedules(&self) -> Result<Vec<ScheduleView>, Error> {
        self.get("/v1/schedules").await
    }

    /// Every queue, with its waiting and running runs.
    pub async fn queues(&self) -> Result<Vec<QueueView>, Error> {
        self.get("/v1/queues").await
    }

    /// The pause of everything, if there is one.
    pub async fn everything_paused(&self) -> Result<Option<PauseView>, Error> {
        self.get("/v1/pause").await
    }

    /// Holds every run of every job until resumed or the pause ends.
    pub async fn pause_everything(&self, request: &PauseRequest) -> Result<Done, Error> {
        self.post("/v1/pause", Some(request), None).await
    }

    /// Ends a pause of everything.
    pub async fn resume_everything(&self) -> Result<Done, Error> {
        self.post("/v1/resume", None::<&()>, None).await
    }

    /// One page of the overrides from 30 days ago on, by date and then schedule; with a `date`,
    /// only that date's.
    pub async fn overrides(&self, date: Option<NaiveDate>, page: &PageRequest) -> Result<Page<OverrideView>, Error> {
        let filters = date.map(|date| ("date", date.to_string())).into_iter().collect();
        self.get(&page_path(&["v1", "overrides"], filters, page)).await
    }

    /// Saves a dated override of one or more schedules; answers each saved override's id, in the
    /// order of the request's schedules.
    pub async fn add_override(&self, request: &OverrideRequest) -> Result<Vec<i64>, Error> {
        let done: Done = self.post("/v1/overrides", Some(request), None).await?;
        if !done.ids.is_empty() {
            return Ok(done.ids);
        }
        // A scheduler older than `ids` names only the last override.
        named(done.id, "the override's id").map(|id| vec![id])
    }

    /// What an override would change, saving nothing.
    pub async fn preview_override(&self, request: &OverrideRequest) -> Result<Preview, Error> {
        self.post("/v1/overrides?preview=true", Some(request), None).await
    }

    /// Removes a dated override.
    pub async fn remove_override(&self, id: i64) -> Result<Done, Error> {
        self.delete(&path(&["v1", "overrides", &id.to_string()])).await
    }

    /// One page of the backfills, newest first; with a `job`, only that job's.
    pub async fn backfills(&self, job: Option<&str>, page: &PageRequest) -> Result<Page<BackfillView>, Error> {
        let filters = job.map(|job| ("job", job.to_owned())).into_iter().collect();
        self.get(&page_path(&["v1", "backfills"], filters, page)).await
    }

    /// Starts a backfill of a schedule over a range of dates; answers the backfill's id.
    pub async fn start_backfill(&self, request: &BackfillRequest) -> Result<i64, Error> {
        let done: Done = self.post("/v1/backfills", Some(request), None).await?;
        named(done.id, "the backfill's id")
    }

    /// Cancels a running backfill, and the date it is running.
    pub async fn cancel_backfill(&self, id: i64) -> Result<Done, Error> {
        self.post(&path(&["v1", "backfills", &id.to_string(), "cancel"]), None::<&()>, None).await
    }

    /// One page of the audit entries, newest first.
    pub async fn audit(&self, page: &PageRequest) -> Result<Page<AuditEntry>, Error> {
        self.get(&page_path(&["v1", "audit"], Vec::new(), page)).await
    }

    /// Each job's last `days` days (1 to 30, ending today), and yesterday's failures, as this actor
    /// sees them.
    pub async fn report(&self, days: u32) -> Result<Report, Error> {
        self.get(&format!("/v1/report?days={days}")).await
    }

    async fn run_action(&self, id: Uuid, action: &str) -> Result<Done, Error> {
        self.post(&path(&["v1", "runs", &id.to_string(), action]), None::<&()>, None).await
    }
}

/// The value an answer names, or an error saying the scheduler's answer left it out.
fn named<T>(value: Option<T>, what: &'static str) -> Result<T, Error> {
    value.ok_or(Error::Incomplete(what))
}
