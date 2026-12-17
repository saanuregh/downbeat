-- The engine's tables. Every table lives in the `downbeat` schema of the product's database.
-- Rule: a run is one row of `run` from its creation until it is pruned; it has finished once
-- `finished_at` is set.

CREATE TABLE downbeat.chain (
    chain_id     uuid NOT NULL,
    pipeline     text NOT NULL,
    first_task    text NOT NULL,
    started_at   timestamptz NOT NULL DEFAULT now(),
    backfill_id  bigint,
    -- The chain's first run was started with `ignore_conditions`, so every later run of the chain
    -- skips its `dates` rule; no other stored fact carries a forced start past the first run.
    ignore_conditions boolean NOT NULL DEFAULT false,
    cancelled_at timestamptz,
    cancelled_by text,
    CONSTRAINT chain_pk PRIMARY KEY (chain_id)
);
-- A pipeline's newest chains, for the pipelines list and a pipeline's page.
CREATE INDEX chain_pipeline_newest ON downbeat.chain (pipeline, started_at DESC);

-- A run's call log keeps its last ten calls, oldest first.
CREATE FUNCTION downbeat.append_call(log jsonb, call jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(jsonb_agg(e ORDER BY n), '[]'::jsonb)
      FROM (SELECT e, n FROM jsonb_array_elements(log || jsonb_build_array(call)) WITH ORDINALITY AS t(e, n)
             ORDER BY n DESC LIMIT 10) newest
$$;

CREATE TABLE downbeat.run (
    run_id              uuid NOT NULL,
    task_name           text NOT NULL,
    queue               text NOT NULL,
    priority            smallint NOT NULL DEFAULT 0,
    status              text NOT NULL DEFAULT 'queued',
    due_at              timestamptz NOT NULL,
    started_by          text NOT NULL,
    schedule            text,
    chain_id            uuid NOT NULL,
    parents             uuid[] NOT NULL DEFAULT '{}',
    input               jsonb,
    input_hash          text,
    -- The date the run is for; every run has one, whether or not its function reads it.
    for_date            date NOT NULL,
    turn_key            text,
    dry_run             boolean NOT NULL DEFAULT false,
    ignore_conditions   boolean NOT NULL DEFAULT false,
    without_children    boolean NOT NULL DEFAULT false,
    calls               integer NOT NULL DEFAULT 0,
    failures            integer NOT NULL DEFAULT 0,
    interruptions       integer NOT NULL DEFAULT 0,
    call_log            jsonb NOT NULL DEFAULT '[]',
    actor               text,
    created_at          timestamptz NOT NULL DEFAULT now(),
    started_at          timestamptz,
    -- Why a queued run waits, if that was stored, or how a finished one ended.
    reason              text,

    -- While the run is unfinished.
    run_at              timestamptz NOT NULL DEFAULT now(),
    -- When a queued run ends unstarted: its task's `start_within` after it became due, or its schedule's
    -- own expiry when that is sooner.
    expires_at          timestamptz NOT NULL DEFAULT 'infinity',
    -- The same-work rule covers the run: a request for the same work joins it while it has not begun.
    joins_queued_work   boolean NOT NULL DEFAULT false,
    -- A person's longer timeout for this run; zero means no timeout.
    timeout_override    interval,
    -- Raised whenever the run changes hands or ends, so an earlier holder's write changes nothing.
    fence               bigint NOT NULL DEFAULT 0,
    lease_owner         text,
    lease_expires_at    timestamptz,
    function_started_at timestamptz,
    queued_because      text,
    progress            text,
    checkpoint          jsonb,
    -- Who asked for the running function to stop; null when nobody has.
    cancel_requested_by text,

    -- Once it has finished.
    finished_at         timestamptz,
    skipped_because     text,
    failed_because      text,
    error_chain         text[],
    output              jsonb,
    stderr_tail         text,
    -- What the call that ended the run warned about (`run.warn`); NULL when nothing.
    warnings            text[],
    -- Who recorded the outcome when it was not the task ("mark as succeeded"), when, and their
    -- note. Callbacks count their day from marked_at, so a run marked long after it ended is still
    -- delivered.
    marked_by           text,
    marked_at           timestamptz,
    note                text,
    -- An expired run whose task's entry or schedule said `.expire_quietly()` when it expired: it
    -- needs no attention. Stored because no other fact says whether an expiry should alert,
    -- products judge alerts without a registry, and a deploy can remove the setting later.
    expired_quietly     boolean NOT NULL DEFAULT false,
    CONSTRAINT run_pk PRIMARY KEY (run_id),
    CONSTRAINT run_chain_fk FOREIGN KEY (chain_id) REFERENCES downbeat.chain ON DELETE CASCADE,
    CONSTRAINT run_status_known
        CHECK (status IN ('queued', 'running', 'succeeded', 'skipped', 'failed', 'cancelled', 'expired')),
    CONSTRAINT run_started_by_known CHECK (started_by IN ('schedule', 'link', 'person', 'client', 'backfill')),
    CONSTRAINT run_finished_by_status CHECK ((status IN ('queued', 'running')) = (finished_at IS NULL)),
    CONSTRAINT run_finished_has_reason CHECK (finished_at IS NULL OR reason IS NOT NULL),
    -- Only a running run can be asked to stop: a queued run is ended at once when cancelled, and
    -- nothing puts a run with a cancel request back in the queue.
    CONSTRAINT run_cancel_only_while_running CHECK (cancel_requested_by IS NULL OR status = 'running'),
    -- A running run has a lease owner and no other has one: one fact, kept in two columns.
    CONSTRAINT run_owned_while_running CHECK ((status = 'running') = (lease_owner IS NOT NULL)),
    CONSTRAINT run_skipped_because CHECK (skipped_because IS NULL OR status = 'skipped'),
    CONSTRAINT run_failed_because CHECK (failed_because IS NULL OR status = 'failed'),
    CONSTRAINT run_marked CHECK ((marked_by IS NULL) = (marked_at IS NULL)),
    CONSTRAINT run_expired_quietly CHECK (status = 'expired' OR NOT expired_quietly)
);

-- Unfinished runs are few beside the finished ones, so every index that serves them is partial. A
-- query uses one only when its own condition implies the index's, so it must say `finished_at IS NULL`
-- (or the status), and one for finished runs `finished_at IS NOT NULL`.

-- The claim: the most urgent due run in a queue. The task lets it pass over the runs of paused tasks,
-- and of tasks its worker does not serve, without reading them.
CREATE INDEX run_claim ON downbeat.run (queue, priority DESC, run_at, task_name) WHERE status = 'queued';
-- The reaper's sweeps read only the runs they may act on, not the whole queue:
-- the few running runs (lost leases);
CREATE INDEX run_running ON downbeat.run (run_id) WHERE status = 'running';
-- queued runs by when they expire.
CREATE INDEX run_expiring ON downbeat.run (expires_at) WHERE status = 'queued';
-- The list of unfinished runs, newest first.
CREATE INDEX run_unfinished ON downbeat.run (created_at, run_id) WHERE finished_at IS NULL;
-- The same-work rule: the same work (task, date, input hash) has at most one covered run that has not begun.
CREATE UNIQUE INDEX run_same_work ON downbeat.run (task_name, for_date, input_hash)
    WHERE calls = 0 AND joins_queued_work AND finished_at IS NULL;
-- The turn rule: one run at a time holds a turn, from its first call until it ends.
CREATE UNIQUE INDEX run_turn ON downbeat.run (turn_key) WHERE calls > 0 AND finished_at IS NULL;
-- The turn rule: one try at a time of a task with one input, whatever the date, because an `every` task's
-- try begun before midnight would otherwise overlap the next date's. Held only while a try runs
-- (`function_started_at` is cleared whenever the run goes back to the queue or ends), so a run that
-- waits holds up no other date. The claim reads it too, so a blocked run is not claimed again and again.
CREATE UNIQUE INDEX run_try ON downbeat.run (task_name, input_hash) WHERE function_started_at IS NOT NULL;
-- Reading and cancelling a chain, and checking whether a child is already in it.
CREATE INDEX run_chain ON downbeat.run (chain_id, task_name);

-- A task's finished runs, newest first, and its first run.
CREATE INDEX run_task ON downbeat.run (task_name, finished_at DESC) WHERE finished_at IS NOT NULL;
-- A task's latest successes, for `done_within`, `expect_success_every`, expected durations and
-- pruning. Without it a task that mostly skips or fails has its whole history read each time. A run
-- marked as succeeded counts from the marking.
CREATE INDEX run_success ON downbeat.run (task_name, (GREATEST(finished_at, marked_at)) DESC)
    WHERE status = 'succeeded' AND NOT dry_run;
-- The runs list, matching keyset pagination on (finished_at, run_id).
CREATE INDEX run_finished ON downbeat.run (finished_at DESC, run_id DESC) WHERE finished_at IS NOT NULL;
-- Failures, warned runs and expiries that were not quiet: the report's lists.
CREATE INDEX run_attention ON downbeat.run (finished_at DESC)
    WHERE status = 'failed' OR warnings IS NOT NULL OR (status = 'expired' AND NOT expired_quietly);
-- The calendar: what each occurrence of a schedule became.
CREATE INDEX run_schedule ON downbeat.run (schedule, due_at) WHERE schedule IS NOT NULL AND finished_at IS NOT NULL;
-- A task's finished runs by date: .when_changed(), done_on_same_date, latest_date_only and
-- `.unless_already_done()` ask about one date.
CREATE INDEX run_by_date ON downbeat.run (task_name, for_date, finished_at DESC) WHERE finished_at IS NOT NULL;

-- Finished runs waiting for on_event: the ending adds one, and marking a run as succeeded adds it
-- again; delivery claims it by pushing deliver_after ahead and deletes it once delivered. A narrow
-- row of its own, so delivering never rewrites the run and its indexes. No index on
-- deliver_after: the table holds only what waits, and its claim stays a HOT update.
CREATE TABLE downbeat.run_delivery (
    run_id        uuid NOT NULL,
    deliver_after timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT run_delivery_pk PRIMARY KEY (run_id),
    CONSTRAINT run_delivery_run_fk FOREIGN KEY (run_id) REFERENCES downbeat.run ON DELETE CASCADE
);

-- Scheduled requests that made no run, kept two days for the calendar: they joined a queued run
-- of the same work, had their queued run taken over by a later scheduled occurrence, or found the
-- work already done (`.unless_already_done()`). `run_id` is that run.
CREATE TABLE downbeat.occurrence_without_run (
    schedule        text NOT NULL,
    due_at          timestamptz NOT NULL,
    run_id          uuid NOT NULL,
    recorded_at     timestamptz NOT NULL DEFAULT now(),
    skipped_because text NOT NULL,
    -- The calendar: what each occurrence of a schedule became.
    CONSTRAINT occurrence_without_run_pk PRIMARY KEY (schedule, due_at),
    CONSTRAINT occurrence_without_run_skipped_because_known
        CHECK (skipped_because IN ('joined', 'taken_over', 'already_done'))
);

CREATE TABLE downbeat.schedule_state (
    schedule           text NOT NULL,
    watermark          timestamptz NOT NULL,
    next_due_at        timestamptz,
    last_registered_at timestamptz NOT NULL DEFAULT now(),
    -- A hash of the schedule's times as last registered; a change starts it again from now.
    times_hash         text NOT NULL,
    -- When a server first registered the schedule: a task that has never run is overdue from here.
    registered_at      timestamptz NOT NULL DEFAULT now(),
    -- The build that last computed `next_due_at`, so a newer build wakes stale plans without
    -- moving `watermark`.
    planned_build      text NOT NULL,
    CONSTRAINT schedule_state_pk PRIMARY KEY (schedule)
);
-- Finding due schedules on every server poll without scanning the whole table.
CREATE INDEX schedule_state_next_due ON downbeat.schedule_state (next_due_at) WHERE next_due_at IS NOT NULL;

CREATE TABLE downbeat.schedule_override (
    override_id  bigint GENERATED ALWAYS AS IDENTITY,
    schedule     text NOT NULL,
    date         date NOT NULL,
    note         text NOT NULL,
    created_by   text NOT NULL,
    CONSTRAINT schedule_override_pk PRIMARY KEY (override_id),
    CONSTRAINT schedule_override_one_per_date UNIQUE (schedule, date)
);

CREATE TABLE downbeat.pause (
    -- 'all' pauses everything; its name is 'all'.
    kind       text NOT NULL,
    name       text NOT NULL,
    until      timestamptz,
    paused_by  text NOT NULL,
    note       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT pause_pk PRIMARY KEY (kind, name),
    CONSTRAINT pause_kind_known CHECK (kind IN ('schedule', 'task', 'queue', 'all'))
);

CREATE TABLE downbeat.worker (
    worker_id    text NOT NULL,
    queues       jsonb NOT NULL DEFAULT '{}',
    build        text NOT NULL,
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT worker_pk PRIMARY KEY (worker_id)
);

CREATE TABLE downbeat.backfill (
    backfill_id         bigint GENERATED ALWAYS AS IDENTITY,
    task_name            text NOT NULL,
    -- The schedule each date's input and expiry come from; null when the request named none.
    schedule            text,
    -- The task's input for every date; null when it takes none or the schedule gives it.
    input               jsonb,
    from_date           date NOT NULL,
    to_date             date NOT NULL,
    reached             date NOT NULL,
    current_chain_id    uuid,
    continue_on_failure boolean NOT NULL DEFAULT false,
    state               text NOT NULL DEFAULT 'running',
    reason              text,
    created_by          text NOT NULL,
    created_at          timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT backfill_pk PRIMARY KEY (backfill_id),
    CONSTRAINT backfill_state_known CHECK (state IN ('running', 'done', 'failed', 'cancelled')),
    CONSTRAINT backfill_range CHECK (from_date <= to_date)
);
-- One running backfill per task, schedule, input and range, so a request sent twice starts one.
-- Servers also find the running backfills through it on every poll.
CREATE UNIQUE INDEX backfill_once ON downbeat.backfill (task_name, schedule, md5(input::text), from_date, to_date)
    NULLS NOT DISTINCT WHERE state = 'running';

CREATE TABLE downbeat.idempotency (
    actor      text NOT NULL,
    task_name   text NOT NULL,
    key        text NOT NULL,
    run_id     uuid NOT NULL,
    -- A hash of what the first request with the key asked (its input, the date it named and its
    -- options), so the key used again for another request is refused. Kept here because the run may
    -- be pruned first, and does not say what the request left to the task.
    request_hash text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT idempotency_pk PRIMARY KEY (actor, task_name, key)
);

CREATE TABLE downbeat.audit (
    audit_id     bigint GENERATED ALWAYS AS IDENTITY,
    at           timestamptz NOT NULL DEFAULT now(),
    actor        text NOT NULL,
    action       text NOT NULL,
    task_name     text,
    run_id       uuid,
    schedule     text,
    detail       jsonb NOT NULL DEFAULT '{}',
    CONSTRAINT audit_pk PRIMARY KEY (audit_id)
);

-- The few events that open or close a lapse: the watch's overdue and recovered checks (schedule is
-- null) and the schedules list's failing schedules read one entry each.
CREATE INDEX audit_lapses ON downbeat.audit (task_name, schedule, at)
    WHERE action = 'event' AND detail->>'event' IN ('task_overdue', 'task_recovered', 'schedule_failed');

-- The engine's events waiting for on_event, as `run_delivery` holds finished runs.
CREATE TABLE downbeat.event_delivery (
    audit_id      bigint NOT NULL,
    deliver_after timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT event_delivery_pk PRIMARY KEY (audit_id),
    CONSTRAINT event_delivery_audit_fk FOREIGN KEY (audit_id) REFERENCES downbeat.audit ON DELETE CASCADE
);
