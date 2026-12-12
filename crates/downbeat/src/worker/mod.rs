//! The worker: a supervisor that claims runs, keeps their leases, enforces their limits and records
//! how they end. Each function run gets a child process of its own, which its slot starts once it
//! has claimed the run; the worker itself calls only short product code, guarded: preparing a run.

mod call;
mod child_handle;
mod decide;
mod lease;
mod prepare;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause};
use chrono::Utc;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::process::Spawner;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::claim::{self, Claimed, Counts, FunctionStart, Held, Requeue};
use crate::store::ending::{self, Ending};
use crate::store::runs::RunRow;
use crate::store::workers;
pub(crate) use call::CallEnding;
use child_handle::ChildHandle;
use decide::{CallFacts, CallFailure, decide, unreachable};
pub(crate) use decide::{DecisionEnv, decide_date_rule_failed, decide_pure};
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
    pub(crate) reporting_unreachable: Arc<AtomicBool>,
    tasks: Vec<String>,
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
            until: None,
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

/// Runs the worker role until shutdown: one tokio task per slot, plus the worker's own heartbeat.
#[allow(clippy::needless_pass_by_value)] // Owned, because the role runs as a spawned tokio task.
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
        tasks: registry.task_names(),
        id: worker_id(),
        build: build_id(),
        spawner: Spawner::new(),
        shutdown: shutdown.clone(),
        reporting_unreachable: Arc::new(AtomicBool::new(false)),
        registry,
    });
    warn_of_unused_queues(&context.registry, &queues);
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
        let _ = tokio::time::timeout(settings.time_to_stop + Registry::release_time(), async {
            while slots.join_next().await.is_some() {}
        })
        .await;
    }
    refresher.abort();
    workers::remove(&pool, &context.id).await?;
    tracing::info!(worker = %context.id, "worker stopped");
    Ok(())
}

/// Warns about the queues in `DOWNBEAT_QUEUES` that no task in this build uses, such as a
/// misspelt one. The worker still serves them, because during a rollback or a rolling deploy
/// another build's tasks may use them.
fn warn_of_unused_queues(registry: &Registry, queues: &[(String, u32)]) {
    let unused: Vec<&str> = queues
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !registry.tasks.values().any(|task| task.spec.limits.queue.name() == *name))
        .collect();
    if !unused.is_empty() {
        tracing::warn!(
            "DOWNBEAT_QUEUES names queues that no task in this build uses: {}; check their names, or remove them \
             once no build uses them",
            unused.join(", ")
        );
    }
}

async fn register(context: &WorkerContext, queues: &[(String, u32)]) -> sqlx::Result<()> {
    let queues: serde_json::Map<String, serde_json::Value> =
        queues.iter().map(|(name, slots)| (name.clone(), (*slots).into())).collect();
    workers::register(&context.pool, &context.id, serde_json::Value::Object(queues), &context.build).await
}

async fn refresh(context: Arc<WorkerContext>) {
    let mut tick = tokio::time::interval(context.registry.settings.heartbeat);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(error) = workers::refresh(&context.leases, &context.id).await {
            tracing::warn!(%error, "the worker's own heartbeat failed");
        }
    }
}

/// One slot: claim a run from its queue, execute it, repeat.
async fn serve_slot(context: Arc<WorkerContext>, queue: String) {
    let settings = &context.registry.settings;
    while !context.shutdown.stop_claiming.is_cancelled() {
        match claim::claim(&context.pool, &queue, &context.id, settings.lease, &context.tasks).await {
            Ok(Some(claimed)) => execute(&context, claimed).await,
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

/// Database-anchored clock captured when a run is claimed, advancing by monotonic time so host
/// wall-clock skew never affects worker window checks or call timestamps.
#[derive(Clone, Copy)]
pub(super) struct DbClock {
    base: chrono::DateTime<Utc>,
    since: std::time::Instant,
}

impl DbClock {
    fn from_claim(db_now: chrono::DateTime<Utc>) -> Self {
        DbClock { base: db_now, since: std::time::Instant::now() }
    }

    pub(super) fn now(self) -> chrono::DateTime<Utc> {
        self.base + chrono::TimeDelta::from_std(self.since.elapsed()).unwrap_or_default()
    }
}

/// Executes one claimed run and records how its turn ended.
async fn execute(context: &WorkerContext, claimed: Claimed) {
    let Claimed { run, chain_ignores_conditions, db_now } = claimed;
    let clock = DbClock::from_claim(db_now);
    let held = Held { run_id: run.run_id, fence: run.fence };
    let settings = &context.registry.settings;
    let mut lease = Lease::keep(&context.leases, held, settings.heartbeat, settings.lease);
    let decision = match context.registry.task(&run.task_name) {
        // A run queued before a deploy switched its task off; the task's own code is not called.
        Some(task) if let Some(reason) = task.off() => {
            Decision::End(Ending::skipped(SkippedBecause::TaskSkipped, reasons::skipped_off(task.spec.name, reason)))
        }
        // A dry run reaches a task that does not take `DryRun` when it was queued before the task
        // stopped taking it, or retried from such a run; the function cannot be told it is a dry run.
        Some(task) if !task.can_run(run.dry_run) => {
            Decision::End(Ending::failed(FailedBecause::BadInput, reasons::cannot_dry_run(task.spec.name)))
        }
        Some(task) => drive(context, &run, chain_ignores_conditions, task, &mut lease, clock).await,
        None => Decision::child_failed("this worker's build does not have the task"),
    };
    drop(lease);
    record(context, &run, decision).await;
}

/// Prepares the run if it has not begun, takes its turn, calls the function and decides. A
/// function is called in a new child, started once the run is prepared, so a run that a condition
/// stops never starts one; the child is killed when the call ends. `chain_ignores_conditions`
/// says the run's chain was started with `ignore_conditions`.
async fn drive(
    context: &WorkerContext,
    run: &RunRow,
    chain_ignores_conditions: bool,
    task: &RegisteredTask,
    lease: &mut Lease,
    clock: DbClock,
) -> Decision {
    let input = if run.has_begun() {
        let input = run.input.clone().unwrap_or(serde_json::Value::Null);
        if let Err(decision) =
            prepare::check_latest_start_again(context, run, chain_ignores_conditions, task, &input, clock)
        {
            return decision;
        }
        input
    } else {
        match prepare::prepare(context, run, chain_ignores_conditions, task, lease, clock).await {
            Ok(input) => input,
            Err(decision) => return decision,
        }
    };

    // The child is started before the turn, so a child that fails to start never leaves a run that
    // holds its turn without having been called.
    let mut child = match ChildHandle::start(&context.spawner, context.registry.settings.child_ready_within).await {
        Ok(child) => child,
        Err(error) => {
            return Decision::child_failed(&format!("the worker could not start a child process ({error})"));
        }
    };

    // A run that lost its turn drops its unused child here, which kills it.
    if let Err(decision) = take_turn(context, run, task).await {
        return decision;
    }

    let started_at = clock.now();
    let (outcome, warnings) = call::function(context, &mut child, run, task, input, lease).await;
    decide(context, run, task, outcome, warnings, started_at, clock.now())
}

/// Records the function's start, which takes the run's turn: what to record instead when it
/// cannot.
#[allow(clippy::result_large_err)] // As for `prepare`.
async fn take_turn(context: &WorkerContext, run: &RunRow, task: &RegisteredTask) -> Result<(), Decision> {
    let held = Held { run_id: run.run_id, fence: run.fence };
    match claim::function_started(&context.pool, held, context.registry.settings.lease).await {
        Ok(FunctionStart::Started) => Ok(()),
        Ok(FunctionStart::TurnTaken) => Err(waiting_turn(task)),
        Ok(FunctionStart::Lost) => Err(Decision::Nothing),
        Err(error) => Err(Decision::database(error)),
    }
}

/// A run that lost the race for its turn goes back at once. Its stored reason names no holder: the
/// views work out who holds the turn on every read.
fn waiting_turn(task: &RegisteredTask) -> Decision {
    Decision::Requeue(Requeue {
        delay: Duration::ZERO,
        until: None,
        because: QueuedBecause::WaitingTurn,
        reason: reasons::waiting_turn(None, task.spec.limits.turn),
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
    let mut failed_writes = 0;
    loop {
        let result = match &decision {
            Decision::Nothing => return,
            Decision::End(ending) => ending::end_for_task(
                &context.pool,
                &context.registry,
                &run.task_name,
                run.run_id,
                run.chain_id,
                run.fence,
                ending.clone(),
            )
            .await
            .map(|_| None),
            Decision::Requeue(requeue) => {
                claim::requeue(&context.pool, held, requeue).await.map(|answer| match answer {
                    // Someone asked for a cancel while the function ran: the run ends instead.
                    claim::Requeued::CancelRequested(by) => {
                        Some(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)).with_call(requeue.call.clone()))
                    }
                    claim::Requeued::Queued | claim::Requeued::Lost => None,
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
    let bytes = uuid::Uuid::new_v4().into_bytes();
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// What build this process is: `DOWNBEAT_BUILD` when set, otherwise the binary's name and age.
pub(crate) fn build_id() -> String {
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
