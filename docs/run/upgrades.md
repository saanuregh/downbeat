# Upgrades

For operators rolling out a new build of the product. It covers schema migrations, migrating as a
separate deploy step, database users, what happens while old and new builds run side by side, and
what a deploy does to schedules.

## Migrations

By default every role brings the `downbeat` schema up to date when it starts, and so does
`InAppClient::connect`.

- Migrations run under an advisory lock, so several processes starting together are safe.
- Migrations are additive, so an engine one version older keeps working against the newer schema
  during a rolling deploy.
- An engine refuses to start against a schema that has a migration it does not know and that is
  marked as breaking. Its log says "the database's downbeat schema is at version N, which this
  engine (schema M) cannot use; deploy a newer build" (`downbeat::Error::NewerSchema`). Deploy the
  newer build instead.

## Migrating as a separate step

To keep schema changes to a controlled deploy step, or to keep the right to change the schema
away from the services' database user, tell the definition:

```rust
definition.migrations(downbeat::Migrations::Manual);
```

Then run the step before you roll out:

```sh
<binary> migrate   # reads DOWNBEAT_DATABASE_URL
```

- `migrate` brings the schema up to date and exits. Several at once are safe, and running it
  again changes nothing. From code, `downbeat::migrate(&database_url).await` does the same.
- With `Manual`, no role and no `InAppClient` migrates. One whose schema lacks a migration it
  knows refuses to start, rather than run and fail later on a missing table. Its log says "the
  database's downbeat schema is at version N, but this engine needs version M; … run
  `<binary> migrate` (or downbeat::migrate) first" (`downbeat::Error::OlderSchema`).
- When the database cannot be reached, the log shows the database library's own error
  (`downbeat::Error::Database`).

## Database users

- The user that migrates needs to create the `downbeat` schema the first time, and to change it
  after that.
- The services' user needs only to read and write the `downbeat` schema. Grant that with
  `ALTER DEFAULT PRIVILEGES`, run as the migrating user, because a grant on the existing tables
  does not cover the tables and sequences a later migration creates.

## Rolling deploys

Old and new builds may run against one database at the same time.

- A worker claims only runs of tasks its own build contains. A new task's runs wait for a new
  worker; a removed task's queued runs wait for an old one.
- A queued run of a task a process's build does not have fails once it has waited long enough,
  usually because the task was removed or renamed. During a long rolling deploy, an old process
  can end a new task's runs this way too. How long it waits is in
  [`task_not_registered`](../operate/runs.md#how-a-run-failed-failed_because).
- A task that becomes dated finds its queued runs without a date. Each fails as `bad_input` when a
  worker claims it; start the runs again for the dates they were meant for.
- A dry run of a task that does not take `DryRun` may be queued at a deploy: one queued before its
  task stopped taking `DryRun`, or a child an older build created in a dry chain, since an older
  build gave every child of a dry run the flag. Each fails as `bad_input` when a new worker claims
  it, before its function is called, because the function cannot be told it is a dry run. Retrying
  such a run is refused for the same reason.
- A deploy that switches a task [off](../build/schedules.md#different-deployments) leaves runs
  queued before it: each is skipped as `task_skipped` when a new worker claims it, before its
  function is called. A call already running finishes; a retry it leads to is skipped the same
  way, as is a run an old server creates during the deploy. A backfill still running stops, with
  the same reason. A task told overdue before is told recovered once, so its incident closes.
- A run stored with `started_by = task` came from `run.start`, which earlier versions had. It stays
  readable, and the API and console show it as started by `task`. An older build's workers still
  start runs this way until they are replaced.
- Deploying a worker interrupts the runs it holds. They go back to the queue and never count as a
  failed attempt; see [shutdown timing](deploy.md#shutdown-and-deploy-timing).
- Every server registers its schedules again every minute, so schedules added, changed or removed
  take effect as servers restart; see [schedules across deploys](#schedules-across-deploys).
- An answer from the API may carry a word an older client does not know; the Rust client reads it
  as `Unknown` ([API reference](../reference/api.md#words)).

## Schedules across deploys

Each schedule's state is stored in the database: the time up to which it has fired, and when it is
next due. That makes deploys predictable:

| Event | Behaviour |
| --- | --- |
| A schedule appears for the first time | It starts from now. Nothing in the past fires. |
| A schedule that no server has registered for ten minutes comes back | It starts from now. |
| Its times or the definition's zone change | It starts again from a few seconds before now, so a new time earlier today does not fire. |
| Its rule changes | Nothing starts again: the new rule decides from the next occurrence. |
| It is renamed | It is a new schedule: it starts from now. Its pauses, overrides and calendar history stay under the old name. |
| It is removed | Runs it already created still run. |
| A task is removed | Its queued runs fail as `task_not_registered`; see [rolling deploys](#rolling-deploys). |
| The database clock steps backwards | The time up to which a schedule has fired never moves back, so nothing fires twice. |

Any number of servers may run at once. Each schedule's state row is locked while it fires, so an
occurrence fires once, without a leader. The exact rules are in
[section 8 of the specification](../engine/spec.md#8-schedules-and-occurrences).
