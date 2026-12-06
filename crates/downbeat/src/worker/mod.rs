//! The worker: a supervisor that claims runs, keeps their leases, enforces their limits and records
//! how they end. Each function run gets a child process of its own, which its slot started ahead
//! as a spare; the worker itself calls only short product code, guarded: preparing a run, a
//! program job's function and its output check.

mod call;
mod child_handle;
mod decide;
mod lease;
mod prepare;

use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{QueuedBecause, RunStatus, StartedBy};
use chrono::Utc;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::child_process::protocol::ChildStart;
use crate::events::Event;
use crate::job::{Body, OutputFn, ProgramFn, Started};
use crate::process::Spawner;
use crate::reasons;
use crate::registry::{RegisteredJob, Registry};
use crate::start_options::StartOptions;
use crate::starting::{self, CheckedStart};
use crate::store::claim::{self, Counts, FunctionStart, Held, Requeue};
use crate::store::ending::{self, Ending};
use crate::store::runs::RunRow;
use crate::store::{audit, workers};
use child_handle::{ChildHandle, Spare};
use decide::{CallFacts, CallFailure, decide, unreachable};
use lease::Lease;

/// The two phases of stopping: first no new claims, then stop what is running.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shutdown {
    pub(crate) stop_claiming: CancellationToken,
    pub(crate) stop_running: CancellationToken,
}

/// What every slot of a worker shares.
pub(crate) struct WorkerContext {
    pub(crate) pool: PgPool,
    /// Heartbeats and checkpoints only, so they never wait behind the other statements.
    leases: PgPool,
    pub(crate) registry: Arc<Registry>,
    pub(crate) id: String,
    pub(crate) build: String,
    pub(crate) spawner: Spawner,
    pub(crate) shutdown: Shutdown,
    jobs: Vec<String>,
}

/// What to record about a run once its turn with this worker is over.
#[derive(Debug)]
pub(crate) enum Decision {
    End(Ending),
    Requeue(Requeue),
    /// The worker no longer holds the run, or cannot write: record nothing.
    Nothing,
}

impl Decision {
    fn child_failed(reason: &str) -> Decision {
        Decision::Requeue(Requeue {
            delay: Duration::from_secs(10),
            because: QueuedBecause::NoFreeWorker,
            reason: reasons::requeued(reason),
            counts: Counts::Neither,
            call: None,
        })
    }

    #[allow(clippy::needless_pass_by_value)] // Used as `map_err(Decision::database)`.
    fn database(error: sqlx::Error) -> Decision {
        tracing::error!(%error, "a database error while handling a run; its lease will lapse and it will be retried");
        Decision::Nothing
    }
}

/// Runs the worker role until shutdown: one task per slot, plus the worker's own heartbeat.
#[allow(clippy::needless_pass_by_value)] // Owned, because the role runs as a spawned task.
pub(crate) async fn serve(
    pool: PgPool,
    leases: PgPool,
    registry: Arc<Registry>,
    queues: Vec<(String, u32)>,
    shutdown: Shutdown,
) -> sqlx::Result<()> {
    let context = Arc::new(WorkerContext {
        pool: pool.clone(),
        leases,
        jobs: registry.job_names(),
        id: worker_id(),
        build: build_id(),
        spawner: Spawner::new(),
        shutdown: shutdown.clone(),
        registry,
    });
    register(&context, &queues).await?;
    tracing::info!(worker = %context.id, ?queues, "worker started");

    let refresher = tokio::spawn(refresh(Arc::clone(&context)));
    let mut slots = tokio::task::JoinSet::new();
    for (queue, count) in &queues {
        for _ in 0..*count {
            slots.spawn(serve_slot(Arc::clone(&context), queue.clone()));
        }
    }

    shutdown.stop_claiming.cancelled().await;
    let settings = &context.registry.settings;
    tracing::info!(worker = %context.id, "stopping: no new claims; waiting for running functions");
    let drained = tokio::time::timeout(settings.drain(), async { while slots.join_next().await.is_some() {} }).await;
    if drained.is_err() {
        shutdown.stop_running.cancel();
        let _ = tokio::time::timeout(settings.kill_grace + Registry::release_time(), async {
            while slots.join_next().await.is_some() {}
        })
        .await;
    }
    refresher.abort();
    workers::remove(&pool, &context.id).await?;
    tracing::info!(worker = %context.id, "worker stopped");
    Ok(())
}

async fn register(context: &WorkerContext, queues: &[(String, u32)]) -> sqlx::Result<()> {
    let queues: serde_json::Map<String, serde_json::Value> =
        queues.iter().map(|(name, slots)| (name.clone(), (*slots).into())).collect();
    workers::register(&context.pool, &context.id, serde_json::Value::Object(queues), &context.jobs, &context.build)
        .await
}

async fn refresh(context: Arc<WorkerContext>) {
    let mut tick = tokio::time::interval(context.registry.settings.heartbeat);
    loop {
        tick.tick().await;
        if let Err(error) = workers::refresh(&context.pool, &context.id).await {
            tracing::warn!(%error, "the worker's own heartbeat failed");
        }
    }
}

/// One slot: claim a run from its queue, execute it, repeat. The spare is killed when the slot
/// stops.
async fn serve_slot(context: Arc<WorkerContext>, queue: String) {
    let settings = &context.registry.settings;
    let mut spare = Spare::start(&context.spawner, context.registry.environment.as_deref());
    while !context.shutdown.stop_claiming.is_cancelled() {
        match claim::claim(&context.pool, &queue, &context.id, settings.lease, &context.jobs).await {
            Ok(Some(run)) => execute(&context, &mut spare, run).await,
            Ok(None) => {
                tokio::select! {
                    () = tokio::time::sleep(settings.poll) => {}
                    () = context.shutdown.stop_claiming.cancelled() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, queue, "claiming failed");
                tokio::time::sleep(settings.poll).await;
            }
        }
    }
}

/// Executes one claimed run and records how its turn ended.
async fn execute(context: &WorkerContext, spare: &mut Spare, mut run: RunRow) {
    let held = Held { run_id: run.run_id, fence: run.fence };
    let settings = &context.registry.settings;
    let mut lease = Lease::keep(&context.leases, held, settings.heartbeat, settings.lease);
    let decision = match context.registry.job(&run.job_name) {
        Some(job) => match date_a_dateless_run(context, &mut run, job).await {
            Ok(()) => drive(context, spare, &run, job, &mut lease).await,
            Err(decision) => decision,
        },
        None => Decision::child_failed("this worker's build does not have the job"),
    };
    // A run that goes back keeps its row, so what its call left for the next heartbeat is stored
    // first; an ending moves the run to the history, which keeps neither.
    if let Decision::Requeue(_) = decision {
        lease.store_pending().await;
    }
    drop(lease);
    record(context, &run, decision).await;
}

/// A run of a job that became dated after the run was queued has no date: it takes the job's
/// default date, as a start without one does, so a deploy that dates a job keeps its queued runs.
/// A date rule that fails here is a failed call, as in preparation.
#[allow(clippy::result_large_err)] // Once per run, as `prepare`; boxing the decision would only add noise.
async fn date_a_dateless_run(context: &WorkerContext, run: &mut RunRow, job: &RegisteredJob) -> Result<(), Decision> {
    if !job.spec.dated || run.for_date.is_some() {
        return Ok(());
    }
    let started_at = Utc::now();
    let date = context
        .registry
        .default_date(job, run.input.as_ref(), started_at)
        .await
        .map_err(|error| CallFacts::new(context, job, run, started_at).date_rule_failed(&error))?;
    claim::set_date(&context.pool, run.run_id, run.fence, date).await.map_err(Decision::database)?;
    run.for_date = Some(date);
    Ok(())
}

/// Prepares the run if it has not begun, takes its turn, calls the function and decides. A
/// function is called in the slot's spare, taken once the run is prepared, so a run that a
/// condition stops never waits for a child; the spare is killed when the call ends and the slot
/// starts its next one.
async fn drive(
    context: &WorkerContext,
    spare: &mut Spare,
    run: &RunRow,
    job: &RegisteredJob,
    lease: &mut Lease,
) -> Decision {
    let input = if run.has_begun() {
        let input = run.input.clone().unwrap_or(serde_json::Value::Null);
        if let Err(decision) = prepare::check_latest_start_again(context, run, job, &input, lease).await {
            return decision;
        }
        input
    } else {
        match prepare::prepare(context, run, job, lease).await {
            Ok(input) => input,
            Err(decision) => return decision,
        }
    };

    let environment = context.registry.environment.as_deref();
    // A program job needs no child: the worker calls its function and starts its program itself. The
    // child is taken before the turn, so a child that fails to start never leaves a run that
    // holds its turn without having been called.
    let call_in = match &job.spec.body {
        Body::Program { program, output } => CallIn::Worker(*program, *output),
        Body::Function(_) => match spare.take(&context.spawner, environment).await {
            Ok(child) => CallIn::Child(child),
            Err(error) => {
                return Decision::child_failed(&format!("the worker could not start a child process ({error})"));
            }
        },
    };

    if let Err(decision) = take_turn(context, run, job).await {
        // The function was never called, so its child is still unused.
        if let CallIn::Child(child) = call_in {
            *spare = Spare::Ready(child);
        }
        return decision;
    }

    let started_at = Utc::now();
    // A program job's program has no way to warn.
    let (outcome, warnings) = match call_in {
        CallIn::Worker(program, output) => {
            (call::program(context, run, job, program, output, input, lease).await, Vec::new())
        }
        CallIn::Child(mut child) => {
            let ended = call::function(context, &mut child, run, job, input, lease).await;
            drop(child);
            if !context.shutdown.stop_claiming.is_cancelled() {
                *spare = Spare::start(&context.spawner, environment);
            }
            ended
        }
    };
    decide(context, run, job, outcome, warnings, started_at)
}

/// Records the function's start, which takes the run's turn: what to record instead when it
/// cannot.
#[allow(clippy::result_large_err)] // As for `prepare`.
async fn take_turn(context: &WorkerContext, run: &RunRow, job: &RegisteredJob) -> Result<(), Decision> {
    let held = Held { run_id: run.run_id, fence: run.fence };
    match claim::function_started(&context.pool, held, context.registry.settings.lease).await {
        Ok(FunctionStart::Started) => Ok(()),
        Ok(FunctionStart::TurnTaken) => Err(waiting_turn(job)),
        Ok(FunctionStart::Lost) => Err(Decision::Nothing),
        Err(error) => Err(Decision::database(error)),
    }
}

/// Where a run's call happens: a program job's function and program in the worker, a function in a
/// child.
enum CallIn {
    Worker(ProgramFn, OutputFn),
    Child(ChildHandle),
}

/// A run that lost the race for its turn goes back at once. Its stored reason names no holder: the
/// views work out who holds the turn on every read.
fn waiting_turn(job: &RegisteredJob) -> Decision {
    Decision::Requeue(Requeue {
        delay: Duration::ZERO,
        because: QueuedBecause::WaitingTurn,
        reason: reasons::waiting_turn(None, job.spec.policy.turn),
        counts: Counts::Neither,
        call: None,
    })
}

/// Writes the decision, fenced. A failed write is tried twice more, a second apart; after that
/// the lease lapses and the reaper takes the run back. A re-queue that turns into a cancel is not
/// a failed write, so it does not use up a try.
async fn record(context: &WorkerContext, run: &RunRow, mut decision: Decision) {
    const TRIES: u32 = 3;
    let held = Held { run_id: run.run_id, fence: run.fence };
    let mut requeued = false;
    let mut failed_writes = 0;
    loop {
        let result = match &decision {
            Decision::Nothing => return,
            Decision::End(ending) => {
                ending::end(&context.pool, &context.registry, run.run_id, run.chain_id, run.fence, ending.clone())
                    .await
                    .map(|_| None)
            }
            Decision::Requeue(requeue) => {
                claim::requeue(&context.pool, held, requeue).await.map(|answer| match answer {
                    // Someone asked for a cancel while the function ran: the run ends instead.
                    claim::Requeued::CancelRequested(by) => {
                        Some(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)).with_call(requeue.call.clone()))
                    }
                    claim::Requeued::Queued => {
                        requeued = true;
                        None
                    }
                    claim::Requeued::Lost => None,
                })
            }
        };
        match result {
            Ok(Some(cancelled)) => decision = Decision::End(cancelled),
            Ok(None) => break,
            Err(error) if failed_writes + 1 < TRIES => {
                failed_writes += 1;
                tracing::warn!(%error, run_id = %run.run_id, "recording a run's ending failed; trying again");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                tracing::error!(%error, run_id = %run.run_id, "recording a run's ending failed; its lease will lapse");
                break;
            }
        }
    }
    if requeued
        && let Decision::Requeue(Requeue { counts: Counts::Interruption, .. }) = decision
        && run.interruptions + 1 >= 3
        && let Ok(mut connection) = context.pool.acquire().await
    {
        let event = Event::RunInterrupted {
            run_id: run.run_id,
            job: run.job_name.clone(),
            times: i32::from(run.interruptions) + 1,
        };
        let _ = audit::event(&mut connection, &event, Some(&run.job_name), Some(run.run_id), None).await;
    }
}

/// `run.start(…)` from a function: a new chain, keyed on the calling run and the call's position.
async fn start_from_job(context: &WorkerContext, run: &RunRow, start: ChildStart) -> Result<Started, String> {
    let options = StartOptions::from_request(&start.request);
    let request = CheckedStart {
        job: start.job,
        input: start.request.input,
        input_hash: start.input_hash,
        turn_value: start.turn_value,
        options,
        started_by: StartedBy::Job,
        actor: Some(format!("run {}", reasons::short(run.run_id))),
        idempotency: Some((format!("run:{}", run.run_id), start.position.to_string())),
        schedule: None,
        for_date: start.request.for_date,
    };
    starting::start(&context.pool, &context.registry, request).await.map_err(|error| error.to_string())
}

/// `<host>-<process id>-<4 hex digits>`; `health` reads the host back out of it.
pub(crate) fn worker_id() -> String {
    let suffix: u16 = rand_suffix();
    format!("{}-{}-{suffix:04x}", host_name(), std::process::id())
}

/// This machine's name, or `worker` when it cannot be read.
pub(crate) fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map_or_else(|_| "worker".to_owned(), |name| name.trim().to_owned())
}

fn rand_suffix() -> u16 {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.subsec_nanos());
    u16::try_from(nanos % 65_536).unwrap_or(0)
}

/// What build this process is: `DOWNBEAT_BUILD` when set, otherwise the binary's name and age.
fn build_id() -> String {
    if let Ok(build) = std::env::var(crate::env::BUILD) {
        return build;
    }
    let exe = std::env::current_exe().ok();
    let name = exe
        .as_ref()
        .and_then(|path| path.file_name())
        .map_or_else(|| "unknown".to_owned(), |name| name.to_string_lossy().into_owned());
    let modified = exe
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_secs());
    format!("{name}@{modified}")
}
