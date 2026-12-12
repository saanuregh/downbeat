-- The engine's tables. Every table lives in the `downbeat` schema of the product's database.
-- Rule: a run is in exactly one of `run` (unfinished) and `run_history` (finished).

CREATE TABLE downbeat.chain (
    chain_id     uuid PRIMARY KEY,
    pipeline     text NOT NULL,
    first_task    text NOT NULL,
    started_at   timestamptz NOT NULL DEFAULT now(),
    backfill_id  bigint,
    -- The chain's first run was started with `ignore_conditions`, so every later run of the chain
    -- skips its `dates` rule; no other stored fact carries a forced start past the first run.
    ignore_conditions boolean NOT NULL DEFAULT false,
    cancelled_at timestamptz,
    cancelled_by text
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
    run_id              uuid PRIMARY KEY,
    task_name            text NOT NULL,
    queue               text NOT NULL,
    priority            smallint NOT NULL DEFAULT 0,
    status              text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running')),
    run_at              timestamptz NOT NULL DEFAULT now(),
    due_at              timestamptz NOT NULL,
    expires_at          timestamptz,
    started_by          text NOT NULL CHECK (started_by IN ('schedule', 'link', 'person', 'client', 'backfill')),
    schedule            text,
    chain_id            uuid NOT NULL REFERENCES downbeat.chain ON DELETE CASCADE,
    parents             uuid[] NOT NULL DEFAULT '{}',
    input               jsonb,
    input_hash          text,
    -- The date the run is for; every run has one, whether or not its function reads it.
    for_date            date NOT NULL,
    -- Rule 1 covers the run: a request for the same work joins it while it has not begun.
    joins_queued_work   boolean NOT NULL DEFAULT false,
    turn_key            text,
    dry_run             boolean NOT NULL DEFAULT false,
    ignore_conditions   boolean NOT NULL DEFAULT false,
    without_children    boolean NOT NULL DEFAULT false,
    -- A person's longer timeout for this run; zero means no timeout.
    timeout_override    interval,
    calls               integer NOT NULL DEFAULT 0,
    failures            smallint NOT NULL DEFAULT 0,
    interruptions       smallint NOT NULL DEFAULT 0,
    fence               bigint NOT NULL DEFAULT 0,
    lease_owner         text,
    lease_expires_at    timestamptz,
    function_started_at timestamptz,
    started_at          timestamptz,
    queued_because      text,
    queued_reason       text,
    progress            text,
    checkpoint          jsonb,
    -- Who asked for the running function to stop; null when nobody has.
    cancel_requested_by text,
    call_log            jsonb NOT NULL DEFAULT '[]',
    actor               text,
    created_at          timestamptz NOT NULL DEFAULT now(),
    -- Only a running run can be asked to stop: a queued run is ended at once when cancelled, and
    -- nothing puts a run with a cancel request back in the queue (spec 3.7).
    CONSTRAINT run_cancel_only_while_running CHECK (cancel_requested_by IS NULL OR status = 'running'),
    -- A running run has a lease owner and a queued one has none: one fact, kept in two columns.
    CONSTRAINT run_owned_while_running CHECK ((status = 'running') = (lease_owner IS NOT NULL))
);

-- The claim: the most urgent due run in a queue. The task lets it pass over the runs of paused tasks,
-- and of tasks its worker does not serve, without reading them.
CREATE INDEX run_claim ON downbeat.run (queue, priority DESC, run_at, task_name) WHERE status = 'queued';
-- The reaper's sweeps read only the runs they may act on, not the whole queue:
-- the few running runs (lost leases);
CREATE INDEX run_running ON downbeat.run (run_id) WHERE status = 'running';
-- queued runs that can expire;
CREATE INDEX run_expiring ON downbeat.run (expires_at) WHERE status = 'queued' AND expires_at IS NOT NULL;
-- queued runs by when they were created: the `start_within` sweep, which counts from the later of
-- `created_at` and `due_at` and so reads only runs created longer ago than the shortest
-- `start_within`; the list of queued runs by age.
CREATE INDEX run_waiting ON downbeat.run (created_at) WHERE status = 'queued';
-- Rule 1: the same work (task, date, input hash) has at most one covered run that has not begun.
CREATE UNIQUE INDEX run_same_work ON downbeat.run (task_name, for_date, input_hash)
    WHERE calls = 0 AND joins_queued_work;
-- Rule 2: one run at a time holds a turn, from its first call until it ends.
CREATE UNIQUE INDEX run_turn ON downbeat.run (turn_key) WHERE calls > 0;
-- Rule 2: one try at a time of a task with one input, whatever the date, because an `every` task's
-- try begun before midnight would otherwise overlap the next date's. Held only while a try runs
-- (`function_started_at` is cleared whenever the run goes back to the queue), so a run that waits
-- holds up no other date. The claim reads it too, so a blocked run is not claimed again and again.
CREATE UNIQUE INDEX run_try ON downbeat.run (task_name, input_hash) WHERE function_started_at IS NOT NULL;
-- Reading and cancelling a chain, and checking whether a child is already in it.
CREATE INDEX run_chain ON downbeat.run (chain_id, task_name);

CREATE TABLE downbeat.run_history (
    run_id           uuid PRIMARY KEY,
    task_name         text NOT NULL,
    queue            text NOT NULL,
    priority         smallint NOT NULL,
    due_at           timestamptz NOT NULL,
    started_by       text NOT NULL,
    schedule         text,
    chain_id         uuid NOT NULL REFERENCES downbeat.chain ON DELETE CASCADE,
    parents          uuid[] NOT NULL DEFAULT '{}',
    input            jsonb,
    input_hash       text,
    for_date         date NOT NULL,
    turn_key         text,
    dry_run          boolean NOT NULL DEFAULT false,
    without_children boolean NOT NULL DEFAULT false,
    calls            integer NOT NULL DEFAULT 0,
    failures         smallint NOT NULL DEFAULT 0,
    interruptions    smallint NOT NULL DEFAULT 0,
    call_log         jsonb NOT NULL DEFAULT '[]',
    actor            text,
    created_at       timestamptz NOT NULL,
    status           text NOT NULL CHECK (status IN ('succeeded', 'skipped', 'failed', 'cancelled', 'expired')),
    skipped_because  text,
    failed_because   text,
    reason           text NOT NULL,
    error_chain      text[],
    output           jsonb,
    stderr_tail      text,
    -- What the call that ended the run warned about (`run.warn`); NULL when nothing.
    warnings         text[],
    started_at       timestamptz,
    finished_at      timestamptz NOT NULL DEFAULT now(),
    -- Who recorded the outcome when it was not the task ("mark as succeeded"), when, and their
    -- note. Callbacks count their day from marked_at, so a run marked long after it ended is still
    -- delivered.
    marked_by        text,
    marked_at        timestamptz,
    note             text,
    -- An expired run whose task's entry or schedule said `.expire_quietly()` when it expired: it
    -- needs no attention. Stored because no other fact says whether an expiry should alert,
    -- products judge alerts without a registry, and a deploy can remove the setting later.
    expired_quietly  boolean NOT NULL DEFAULT false
);

-- A task's runs; "last success" for needs and expect_success_every.
CREATE INDEX run_history_task ON downbeat.run_history (task_name, finished_at DESC);
-- The runs list, matching keyset pagination on (finished_at, run_id).
CREATE INDEX run_history_finished ON downbeat.run_history (finished_at DESC, run_id DESC);
-- Marked-as-succeeded runs: lets waits_for_success and pruning find the latest mark in one index lookup.
CREATE INDEX run_history_marked ON downbeat.run_history (task_name, marked_at DESC) WHERE marked_at IS NOT NULL;
-- Reading a chain; how a child's parents ended.
CREATE INDEX run_history_chain ON downbeat.run_history (chain_id);
-- Failures, warned runs and expiries that were not quiet: the report's lists.
CREATE INDEX run_history_attention ON downbeat.run_history (finished_at DESC)
    WHERE status = 'failed' OR warnings IS NOT NULL OR (status = 'expired' AND NOT expired_quietly);
-- The calendar: what each occurrence of a schedule became.
CREATE INDEX run_history_schedule ON downbeat.run_history (schedule, due_at) WHERE schedule IS NOT NULL;
-- A task's runs by date: .when_changed(), done_on_same_date, latest_date_only and `.unless_already_done()`
-- ask about one date.
CREATE INDEX run_history_by_date ON downbeat.run_history (task_name, for_date, finished_at DESC);
-- Finished runs waiting for on_event: the ending adds one, and marking a run as succeeded adds it
-- again; delivery claims it by pushing deliver_after ahead and deletes it once delivered. A narrow
-- row of its own, so delivering never rewrites the history row and its indexes. No index on
-- deliver_after: the table holds only what waits, and its claim stays a HOT update.
CREATE TABLE downbeat.run_delivery (
    run_id        uuid PRIMARY KEY REFERENCES downbeat.run_history ON DELETE CASCADE,
    deliver_after timestamptz NOT NULL DEFAULT now()
);

-- Scheduled requests that made no run, kept two days for the calendar: they joined a queued run
-- of the same work, had their queued run taken over by a later scheduled occurrence, or found the
-- work already done (`.unless_already_done()`). `run_id` is that run.
CREATE TABLE downbeat.occurrence_without_run (
    schedule        text NOT NULL,
    due_at          timestamptz NOT NULL,
    run_id          uuid NOT NULL,
    recorded_at     timestamptz NOT NULL DEFAULT now(),
    skipped_because text NOT NULL CHECK (skipped_because IN ('joined', 'taken_over', 'already_done')),
    -- The calendar: what each occurrence of a schedule became.
    PRIMARY KEY (schedule, due_at)
);

CREATE TABLE downbeat.schedule_state (
    schedule           text PRIMARY KEY,
    watermark          timestamptz NOT NULL,
    next_due_at        timestamptz,
    last_registered_at timestamptz NOT NULL DEFAULT now(),
    -- A hash of the schedule's times as last registered; a change starts it again from now.
    times_hash         text NOT NULL DEFAULT '',
    -- When a server first registered the schedule: a task that has never run is overdue from here.
    registered_at      timestamptz NOT NULL DEFAULT now(),
    -- The build that last computed `next_due_at`, so a newer build wakes stale plans without
    -- moving `watermark`.
    planned_build      text NOT NULL DEFAULT ''
);
-- Finding due schedules on every server poll without scanning the whole table.
CREATE INDEX schedule_state_next_due ON downbeat.schedule_state (next_due_at) WHERE next_due_at IS NOT NULL;

CREATE TABLE downbeat.schedule_override (
    override_id  bigserial PRIMARY KEY,
    schedule     text NOT NULL,
    date         date NOT NULL,
    note         text NOT NULL,
    created_by   text NOT NULL,
    UNIQUE (schedule, date)
);

CREATE TABLE downbeat.pause (
    -- 'all' pauses everything; its name is 'all'.
    kind       text NOT NULL CHECK (kind IN ('schedule', 'task', 'queue', 'all')),
    name       text NOT NULL,
    until      timestamptz,
    paused_by  text NOT NULL,
    note       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, name)
);

CREATE TABLE downbeat.worker (
    worker_id    text PRIMARY KEY,
    queues       jsonb NOT NULL DEFAULT '{}',
    build        text NOT NULL,
    last_seen_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE downbeat.backfill (
    backfill_id         bigserial PRIMARY KEY,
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
    state               text NOT NULL DEFAULT 'running' CHECK (state IN ('running', 'done', 'failed', 'cancelled')),
    reason              text,
    created_by          text NOT NULL,
    created_at          timestamptz NOT NULL DEFAULT now()
);
-- Driving running backfills on every server poll without scanning finished ones.
CREATE INDEX backfill_running ON downbeat.backfill (backfill_id) WHERE state = 'running';

CREATE TABLE downbeat.idempotency (
    actor      text NOT NULL,
    task_name   text NOT NULL,
    key        text NOT NULL,
    run_id     uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (actor, task_name, key)
);

CREATE TABLE downbeat.audit (
    audit_id     bigserial PRIMARY KEY,
    at           timestamptz NOT NULL DEFAULT now(),
    actor        text NOT NULL,
    action       text NOT NULL,
    task_name     text,
    run_id       uuid,
    schedule     text,
    detail       jsonb NOT NULL DEFAULT '{}'
);

-- Pruning's hourly delete of entries older than a year; without it each pass reads the whole
-- table. The audit list orders by audit_id and does not use it.
CREATE INDEX audit_at ON downbeat.audit (at DESC);
-- The few events that open or close a lapse: the watch's overdue and recovered checks (schedule is
-- null) and the schedules list's failing schedules read one entry each.
CREATE INDEX audit_lapses ON downbeat.audit (task_name, schedule, at)
    WHERE action = 'event' AND detail->>'event' IN ('task_overdue', 'task_recovered', 'schedule_failed');

-- The engine's events waiting for on_event, as `run_delivery` holds finished runs.
CREATE TABLE downbeat.event_delivery (
    audit_id      bigint PRIMARY KEY REFERENCES downbeat.audit ON DELETE CASCADE,
    deliver_after timestamptz NOT NULL DEFAULT now()
);
