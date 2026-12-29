//! The worker: a supervisor that claims runs, keeps their leases, enforces their limits and records
//! how they end. Each function run gets a child process of its own, which its slot starts once it
//! has claimed the run; the worker itself calls only short product code, guarded: preparing a run.

mod build_id;
mod call;
mod child_handle;
mod decide;
mod lease;
mod prepare;
mod record;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause};
use jiff::Timestamp;
use sqlx::PgPool;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::definition::Settings;
use crate::periodic::restarted;
use crate::process::Spawner;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::claim::{self, Claimed, FunctionStart, Held, Requeue};
use crate::store::ending::Ending;
use crate::store::runs::RunRow;
use crate::store::{ANSWER_WITHIN, LEASE_ANSWER_WITHIN, answered, workers};
pub(crate) use build_id::build_id;
#[cfg(feature = "testing")]
pub(crate) use call::{CallEnding, outlives_a_shutdown};
use child_handle::{ChildHandle, ChildLaunch};
use decide::{CallFacts, decide, unreachable};
#[cfg(feature = "testing")]
pub(crate) use decide::{DecisionEnv, decide_fate, decide_pure, decide_ready_by_failed};
use lease::{Lease, StopReason};
pub(crate) use prepare::StoreHistory;

/// The two phases of stopping: first no new claims, then stop what is running.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shutdown {
    pub(crate) stop_claiming: CancellationToken,
    pub(crate) stop_running: CancellationToken,
}

/// What every slot of a worker shares.
pub(crate) struct WorkerContext {
    pub(crate) pool: PgPool,
    /// Heartbeats only, so they never wait behind claims, endings, or user checkpoints.
    leases: PgPool,
    pub(crate) registry: Arc<Registry>,
    pub(crate) id: String,
    pub(crate) build: String,
    pub(crate) spawner: Spawner,
    child_launch: ChildLaunch,
    pub(crate) shutdown: Shutdown,
    pub(crate) reporting_unreachable: Arc<AtomicBool>,
    tasks: Vec<String>,
}

/// Per-run context shared across preparation, child execution, and decision evaluation.
struct RunCtx<'a> {
    worker: &'a WorkerContext,
    run: &'a mut RunRow,
    chain_ignores_conditions: bool,
    in_backfill: bool,
    /// When the run expires if it has not started, if it does.
    expires_at: Option<Timestamp>,
    task: &'a RegisteredTask,
    lease: &'a mut Lease,
    clock: DbClock,
    /// True once the run started with a checkpoint or stored a new checkpoint during this call.
    has_checkpoint: bool,
}

impl RunCtx<'_> {
    fn held(&self) -> Held {
        Held { run_id: self.run.run_id, fence: self.run.fence }
    }

    fn ignores_conditions(&self) -> bool {
        self.run.ignore_conditions || self.chain_ignores_conditions
    }

    fn limits(&self) -> call::Limits {
        call::Limits::of(self.run, self.task, &self.worker.registry)
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn facts(&self, started_at: Timestamp, now: Timestamp) -> CallFacts<'_> {
        CallFacts::new(self.worker, self.task, self.run, started_at, now)
    }
}

/// What to record about a run once its turn with this worker is over.
#[derive(Debug)]
pub(crate) enum Decision {
    End(Ending),
    Requeue(Requeue),
    /// Put the run back after a database error or a stop before its function was called. Tried
    /// once: if that write fails too, the lease lapses and the reaper takes the run back.
    PutBack(Requeue),
    /// The worker no longer holds the run, or cannot write: record nothing.
    Nothing,
}

impl Decision {
    fn child_failed(reason: &str) -> Decision {
        Decision::Requeue(Requeue {
            delay: Duration::from_secs(10),
            ..Requeue::new(QueuedBecause::NoFreeWorker, reasons::requeued(reason))
        })
    }

    /// Nothing was called yet, so nothing counts, and the run goes back to be claimed after `delay`.
    fn put_back(delay: Duration, reason: &str) -> Decision {
        Decision::PutBack(Requeue { delay, ..Requeue::new(QueuedBecause::NoFreeWorker, reasons::requeued(reason)) })
    }

    #[allow(clippy::needless_pass_by_value)] // Used as `map_err(Decision::database)`.
    fn database(error: sqlx::Error) -> Box<Decision> {
        tracing::error!(%error, "a database error before a run's function was called; putting the run back");
        let reason = format!("a database error stopped the run before its function was called ({error})");
        Box::new(Decision::put_back(Duration::from_secs(5), &reason))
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
        pool,
        leases,
        tasks: registry.task_names(),
        id: worker_id(),
        build: build_id(),
        spawner: Spawner::new(),
        child_launch: ChildLaunch::capture(),
        shutdown: shutdown.clone(),
        reporting_unreachable: Arc::new(AtomicBool::new(false)),
        registry,
    });
    warn_of_unused_queues(&context.registry, &queues);
    register(&context, &queues).await?;
    tracing::info!(worker = %context.id, ?queues, "worker started");

    let refresher = tokio::spawn(refresh(Arc::clone(&context), queues_json(&queues)));
    let mut slots = tokio::task::JoinSet::new();
    let mut polling: HashMap<&str, Arc<tokio::sync::Mutex<()>>> = HashMap::new();
    for (queue, count) in &queues {
        let polling = polling.entry(queue.as_str()).or_default();
        for _ in 0..*count {
            let (context, queue, polling) = (Arc::clone(&context), queue.clone(), Arc::clone(polling));
            // A run its slot held when it panicked is taken back once its lease ends, as from a lost worker.
            slots.spawn(restarted(
                context.registry.settings.poll,
                context.shutdown.stop_claiming.clone(),
                "a worker slot",
                move || serve_slot(Arc::clone(&context), queue.clone(), Arc::clone(&polling)),
            ));
        }
    }

    shutdown.stop_claiming.cancelled().await;
    let stop_began = Instant::now();
    let settings = &context.registry.settings;
    tracing::info!(worker = %context.id, "stopping: no new claims; waiting for running functions");
    let drained = tokio::time::timeout(settings.drain(), async {
        tokio::select! {
            () = async { while slots.join_next().await.is_some() {} } => true,
            () = shutdown.stop_running.cancelled() => false,
        }
    })
    .await;
    if !matches!(drained, Ok(true)) {
        shutdown.stop_running.cancel();
        let _ = tokio::time::timeout(settings.time_to_stop + Settings::RELEASE_TIME, async {
            while slots.join_next().await.is_some() {}
        })
        .await;
    }
    // A slot still trying to write a decision stops here, so the worker keeps to `shutdown_within`: its
    // lease lapses, and the reaper takes its run back.
    slots.shutdown().await;
    refresher.abort();
    // Bounded removal on the dedicated lease pool so a transient DB outage at shutdown never adds
    // 10 s past `shutdown_within` or turns a clean shutdown into a non-zero exit code.
    let remove_within = settings
        .shutdown_within
        .saturating_sub(stop_began.elapsed())
        .clamp(Duration::from_millis(500), Duration::from_secs(2));
    if let Err(error) = answered(remove_within, workers::remove(&context.leases, &context.id)).await {
        tracing::warn!(%error, worker = %context.id, "removing worker row on shutdown failed");
    }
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

/// The queues with their slots, as the worker's row stores them.
fn queues_json(queues: &[(String, u32)]) -> serde_json::Value {
    serde_json::Value::Object(queues.iter().map(|(name, slots)| (name.clone(), (*slots).into())).collect())
}

async fn register(context: &WorkerContext, queues: &[(String, u32)]) -> sqlx::Result<()> {
    let queues = queues_json(queues);
    answered(ANSWER_WITHIN, workers::seen(&context.pool, &context.id, &queues, &context.build)).await
}

async fn refresh(context: Arc<WorkerContext>, queues: serde_json::Value) {
    let mut tick = tokio::time::interval(context.registry.settings.heartbeat);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let seen = workers::seen(&context.leases, &context.id, &queues, &context.build);
        if let Err(error) = answered(LEASE_ANSWER_WITHIN, seen).await {
            tracing::warn!(%error, "the worker's own heartbeat failed");
        }
    }
}

/// One slot: claim a run from its queue, execute it, repeat. A slot that finds nothing waits for
/// `polling`, the queue's turn to poll, so the idle slots of a queue send one claim a `poll`
/// between them; the slot that holds it hands it on as soon as it claims a run, so the next idle
/// slot claims at once and a burst fills every slot.
async fn serve_slot(context: Arc<WorkerContext>, queue: String, polling: Arc<tokio::sync::Mutex<()>>) {
    let stop = &context.shutdown.stop_claiming;
    while !stop.is_cancelled() {
        if let Some(claim) = claim_once(&context, &queue).await {
            execute(&context, claim).await;
            continue;
        }
        let turn = tokio::select! {
            turn = polling.lock() => turn,
            () = stop.cancelled() => return,
        };
        loop {
            if let Some(claim) = claim_once(&context, &queue).await {
                drop(turn);
                execute(&context, claim).await;
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(context.registry.settings.poll) => {}
                () = stop.cancelled() => return,
            }
        }
    }
}

/// A claimed run, and when the claim was sent: the lease runs from then.
struct Claim {
    claimed: Claimed,
    sent: Instant,
}

/// Claims a run from the queue, if one is due; a failure is logged and claims nothing.
async fn claim_once(context: &WorkerContext, queue: &str) -> Option<Claim> {
    let sent = Instant::now();
    let claiming = claim::claim(&context.pool, queue, &context.id, context.registry.settings.lease, &context.tasks);
    match answered(ANSWER_WITHIN, claiming).await {
        Ok(claimed) => claimed.map(|claimed| Claim { claimed, sent }),
        Err(error) => {
            tracing::warn!(%error, queue, "claiming failed");
            None
        }
    }
}

/// Database-anchored clock captured when a run is claimed, advancing by monotonic time so host
/// wall-clock skew never affects worker window checks or call timestamps.
#[derive(Clone, Copy)]
pub(super) struct DbClock {
    base: Timestamp,
    since: std::time::Instant,
}

impl DbClock {
    fn from_claim(db_now: Timestamp) -> Self {
        DbClock { base: db_now, since: std::time::Instant::now() }
    }

    pub(super) fn now(self) -> Timestamp {
        crate::time::plus(self.base, self.since.elapsed())
    }
}

/// Executes one claimed run and records how its turn ended. The lease is kept until the decision is
/// written.
async fn execute(context: &WorkerContext, claim: Claim) {
    let Claim { claimed: Claimed { mut run, chain_ignores_conditions, in_backfill, expires, db_now }, sent } = claim;
    let clock = DbClock::from_claim(db_now);
    let held = Held { run_id: run.run_id, fence: run.fence };
    let settings = &context.registry.settings;
    let mut lease = Lease::keep(&context.leases, &context.pool, held, settings.heartbeat, settings.lease, sent);
    let decision = match context.registry.task(&run.task_name) {
        // The worker began to stop while the claim was in flight.
        _ if context.shutdown.stop_claiming.is_cancelled() => {
            Decision::put_back(Duration::ZERO, "the worker began to stop as it claimed the run")
        }
        // A run queued before a deploy switched its task off; the task's own code is not called.
        Some(task) if let Some(reason) = task.off() => {
            Decision::End(Ending::skipped(SkippedBecause::TaskSkipped, reasons::skipped_off(task.spec.name, reason)))
        }
        // A dry run reaches a task that does not take `DryRun` when it was queued before the task
        // stopped taking it, or retried from such a run; the function cannot be told it is a dry run.
        Some(task) if !task.can_run(run.dry_run) => {
            Decision::End(Ending::failed(FailedBecause::BadInput, reasons::cannot_dry_run(task.spec.name)))
        }
        Some(task) => {
            let has_checkpoint = run.checkpoint.is_some();
            let mut ctx = RunCtx {
                worker: context,
                run: &mut run,
                chain_ignores_conditions,
                in_backfill,
                expires_at: expires,
                task,
                lease: &mut lease,
                clock,
                has_checkpoint,
            };
            drive(&mut ctx).await
        }
        None => Decision::child_failed("this worker's build does not have the task"),
    };
    record::record(context, &run, decision, &mut lease).await;
}

/// Prepares the run if it has not begun, takes its turn, calls the function and decides. A
/// function is called in a new child, started once the run is prepared, so a run that a condition
/// stops never starts one; the child is killed when the call ends.
async fn drive(ctx: &mut RunCtx<'_>) -> Decision {
    let input = if ctx.run.has_begun() {
        let input = ctx.run.input.clone().unwrap_or(serde_json::Value::Null);
        if let Err(decision) = prepare::check_latest_start_again(ctx, &input).await {
            return *decision;
        }
        input
    } else {
        match prepare::prepare(ctx).await {
            Ok(input) => input,
            Err(decision) => return *decision,
        }
    };

    // The child is started before the turn, so a child that fails to start never leaves a run that
    // holds its turn without having been called. A cancel, a lost lease or a shutdown ends the wait
    // for it, so a run stopped meanwhile is never called.
    let starting = ChildHandle::start(
        &ctx.worker.spawner,
        &ctx.worker.child_launch,
        ctx.worker.registry.settings.child_ready_within,
    );
    let started_at = ctx.now();
    let mut child = match call::watched(ctx.lease, None, &ctx.worker.shutdown.stop_running, starting).await {
        Ok(Ok(child)) => child,
        Ok(Err(error)) => {
            return Decision::child_failed(&format!("the worker could not start a child process ({error})"));
        }
        Err(unfinished) => {
            let facts = ctx.facts(started_at, ctx.now());
            return prepare::cut_short(ctx, &facts, unfinished);
        }
    };

    // A run that lost its turn or was cancelled drops its unused child here, which kills it.
    if let Err(decision) = take_turn(ctx).await {
        return *decision;
    }

    let started_at = ctx.now();
    let (outcome, warnings) = call::function(ctx, &mut child, input.clone()).await;
    // Tear down the child before `decide` (which may run a `ready_by` rule), so it holds no
    // memory or downstream pools while the decision runs.
    drop(child);
    let ended_at = ctx.now();
    decide(ctx, input, outcome, warnings, started_at, ended_at).await
}

/// Records the function's start, which takes the run's turn: what to record instead when it
/// cannot. Checks lease stop, worker shutdown, and `cancel_requested_by IS NULL` so a cancelled
/// run never increments `calls` or starts its function.
async fn take_turn(ctx: &RunCtx<'_>) -> Result<(), Box<Decision>> {
    if let Some(reason) = ctx.lease.stop.borrow().clone() {
        return Err(Box::new(match reason {
            StopReason::CancelRequested(by) => {
                Decision::End(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)))
            }
            StopReason::Unreachable => unreachable(ctx.worker, ctx.run),
            StopReason::Lost => Decision::Nothing,
        }));
    }
    if ctx.worker.shutdown.stop_running.is_cancelled() {
        return Err(Box::new(Decision::put_back(
            Duration::ZERO,
            "the worker shut down before the run's function was called",
        )));
    }
    let starting = claim::function_started(&ctx.worker.pool, ctx.held(), ctx.worker.registry.settings.lease);
    match answered(ANSWER_WITHIN, starting).await {
        Ok(FunctionStart::Started) => Ok(()),
        Ok(FunctionStart::TurnTaken) => Err(Box::new(waiting_turn(ctx.task))),
        Ok(FunctionStart::CancelRequested(by)) => {
            Err(Box::new(Decision::End(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)))))
        }
        Ok(FunctionStart::Lost) => Err(Box::new(Decision::Nothing)),
        Err(error) => Err(Decision::database(error)),
    }
}

/// A run that lost the race for its turn goes back at once. Its stored reason names no holder: the
/// views work out who holds the turn on every read.
fn waiting_turn(task: &RegisteredTask) -> Decision {
    Decision::Requeue(Requeue::new(QueuedBecause::WaitingTurn, reasons::waiting_turn(None, task.spec.limits.turn)))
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
