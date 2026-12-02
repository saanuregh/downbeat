//! One method per endpoint of the control API, in the order of the HTTP API reference. A method
//! that changes something returns an [`Action`] to send or preview.

use chrono::NaiveDate;
use downbeat_api::JobName;
use downbeat_api::types::{
    ActivePause, AuditEntry, BackfillRequest, BackfillView, CalendarDay, ChainView, Done, JobView,
    MarkSucceededRequest, OverrideRequest, OverrideView, Page, PageRequest, PauseRequest, PipelineView, QueueView,
    Report, RunView, RunsQuery, ScheduleView, StartRequest,
};
use reqwest::Method;
use serde::Serialize;
use uuid::Uuid;

use crate::paths_and_answers::{page_path, path};
use crate::{Action, Client, Error, PauseTarget, Start};

// Every method fails when the scheduler cannot be reached or answers with an error; that is said
// once here rather than on each.
#[allow(clippy::missing_errors_doc)]
impl Client {
    /// Every job.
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
        Start { client: self.clone(), path: path(&["v1", "jobs", job, "runs"]), request, key: None }
    }

    /// Start a schedule's job now, with the input the schedule gives an occurrence now. Set the
    /// [start options](Start) and send it with [`Start::send`]; the schedule supplies the input.
    pub fn start_schedule(&self, schedule: &str) -> Start {
        let path = path(&["v1", "schedules", schedule, "runs"]);
        Start { client: self.clone(), path, request: Ok(StartRequest::default()), key: None }
    }

    /// Start a job declared with `downbeat_api::job_name!`: the compiler checks the input type.
    pub fn start_job<J: JobName>(&self, _job: J, input: &J::Input) -> Start {
        self.start(J::NAME, input)
    }

    /// Every pipeline, without their recent chains.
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
    pub fn cancel_chain(&self, id: Uuid) -> Action<Done> {
        self.action(Method::POST, path(&["v1", "chains", &id.to_string(), "cancel"]), None::<&()>, Ok)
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
    pub fn cancel_run(&self, id: Uuid) -> Action<Done> {
        self.run_action(id, "cancel", None::<&()>, Ok)
    }

    /// A new run of a finished run's job with the same input, in the same chain; answers the new
    /// run's id.
    pub fn retry(&self, id: Uuid) -> Action<Uuid> {
        self.run_action(id, "retry", None::<&()>, |done| named(done.run_id, "the new run's id"))
    }

    /// Records a failed run as succeeded, with an output and a note.
    pub fn mark_succeeded(&self, id: Uuid, request: &MarkSucceededRequest) -> Action<Done> {
        self.run_action(id, "mark-succeeded", Some(request), Ok)
    }

    /// Makes a run that is not ready, waits for a need or backs off due at once.
    pub fn check_now(&self, id: Uuid) -> Action<Done> {
        self.run_action(id, "check-now", None::<&()>, Ok)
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

    /// One page of the active pauses, by kind and then name.
    pub async fn pauses(&self, page: &PageRequest) -> Result<Page<ActivePause>, Error> {
        self.get(&page_path(&["v1", "pauses"], Vec::new(), page)).await
    }

    /// Pauses one schedule, job or queue, or everything; pausing it again replaces its note and end.
    pub fn pause(&self, target: &PauseTarget, request: &PauseRequest) -> Action<Done> {
        self.action(Method::PUT, target.path(), Some(request), Ok)
    }

    /// Ends a pause.
    pub fn resume(&self, target: &PauseTarget) -> Action<Done> {
        self.action(Method::DELETE, target.path(), None::<&()>, Ok)
    }

    /// One page of the overrides from 30 days ago on, by date and then schedule; with a `date`,
    /// only that date's.
    pub async fn overrides(&self, date: Option<NaiveDate>, page: &PageRequest) -> Result<Page<OverrideView>, Error> {
        let filters = date.map(|date| ("date", date.to_string())).into_iter().collect();
        self.get(&page_path(&["v1", "overrides"], filters, page)).await
    }

    /// Saves a dated override of one or more schedules; answers each saved override's id, in the
    /// order of the request's schedules.
    pub fn add_override(&self, request: &OverrideRequest) -> Action<Vec<i64>> {
        self.action(Method::POST, "/v1/overrides".to_owned(), Some(request), |done| {
            if !done.ids.is_empty() {
                return Ok(done.ids);
            }
            // A scheduler older than `ids` names only the last override.
            named(done.id, "the override's id").map(|id| vec![id])
        })
    }

    /// Removes a dated override.
    pub fn remove_override(&self, id: i64) -> Action<Done> {
        self.action(Method::DELETE, path(&["v1", "overrides", &id.to_string()]), None::<&()>, Ok)
    }

    /// One page of the backfills, newest first; with a `job`, only that job's.
    pub async fn backfills(&self, job: Option<&str>, page: &PageRequest) -> Result<Page<BackfillView>, Error> {
        let filters = job.map(|job| ("job", job.to_owned())).into_iter().collect();
        self.get(&page_path(&["v1", "backfills"], filters, page)).await
    }

    /// Starts a backfill of a schedule over a range of dates; answers the backfill's id.
    pub fn start_backfill(&self, request: &BackfillRequest) -> Action<i64> {
        self.action(Method::POST, "/v1/backfills".to_owned(), Some(request), |done| named(done.id, "the backfill's id"))
    }

    /// Cancels a running backfill, and the date it is running.
    pub fn cancel_backfill(&self, id: i64) -> Action<Done> {
        self.action(Method::POST, path(&["v1", "backfills", &id.to_string(), "cancel"]), None::<&()>, Ok)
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

    fn run_action<B: Serialize, T>(
        &self,
        id: Uuid,
        action: &str,
        body: Option<&B>,
        answer: fn(Done) -> Result<T, Error>,
    ) -> Action<T> {
        self.action(Method::POST, path(&["v1", "runs", &id.to_string(), action]), body, answer)
    }

    fn action<B: Serialize, T>(
        &self,
        method: Method,
        path: String,
        body: Option<&B>,
        answer: fn(Done) -> Result<T, Error>,
    ) -> Action<T> {
        Action::new(self, method, path, body, answer)
    }
}

/// The value an answer names, or an error saying the scheduler's answer left it out.
fn named<T>(value: Option<T>, what: &'static str) -> Result<T, Error> {
    value.ok_or(Error::Incomplete(what))
}
