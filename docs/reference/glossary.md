# Glossary

For anyone reading the other pages. Each word downbeat uses has one meaning, defined here once with
a link to the page that explains it.

## What the product writes

| Word | Meaning |
| --- | --- |
| Definition | Everything the product tells downbeat: the zone, the state, the settings, the pipelines and `on_event`. Every downbeat process builds it, so it must come out the same in each process of one deployment. See [Tasks](../build/tasks.md#state). |
| Task | A unit of work: a `#[task] async fn` with its input and its output. Its name is the function's name. See [Tasks](../build/tasks.md). |
| Handle | The value `#[task]` puts in place of the function, under the same name. Pipelines, starts and tests name the task through it, never through a string. See [Tasks](../build/tasks.md). |
| Program step | An outside program a task runs as one step of its work, with `run.run_program(Program…)`. See [running programs](../build/program-tasks.md). |
| State | The one value of the product's own, such as connections and clients, that a definition holds and its tasks take as `&State`. It is built once per process, when a task first needs it. See [state](../build/tasks.md#state). |
| Task settings | What a task is and how far it may go, written on its pipeline entry and nowhere else: its limits, its `dates` and `accepts` rules and `latest_date_only`. Every run obeys them, however it was started. See [task settings](../build/limits.md). |
| Limit | One task setting about how a run is done, such as `queue`, `timeout`, `retries` or `one_at_a_time_per`. See [task settings](../build/limits.md). |
| `dates` rule | A task rule: a function of a date, and of the input if the task takes one, true for the task's dates. See [a task's dates](../build/dated-tasks.md#a-tasks-dates). |
| Time function | `.not_before(…)`, `.start_by(…)` or `.finish_by(…)` on a task: a named function of a run's date, and of the input if it takes one, giving a local time, an instant, or `None` for no bound. They say when a date's run may start and by when. See [when a date's run may start](../build/dated-tasks.md#when-a-dates-run-may-start). |
| Latest start | The time after which no try of a run starts: the earliest of the task's `start_by` for the run's date, its `finish_by` less one try, its `start_within` after the run became due, and the expiry its schedule's own window stored on it. A run past it ends `expired`. See [a run that does not start in time](../build/limits.md#a-run-that-does-not-start-in-time). |
| Expire quietly | `.expire_quietly()` on a task, or on a schedule for the runs it makes: those runs that end `expired` need no attention. An `every` schedule's runs always expire quietly. The run's view records it as `expired_quietly`. |
| Schedule's window | `.start_by`, `.finish_by`, `.start_within` and `.expire_quietly` on a schedule, binding only its runs. Stored on each run it makes as the run's expiry. An `every` schedule defaults to `.start_within` its interval and quiet. See [a schedule's own window](../build/schedules.md#a-schedules-own-window). |
| `accepts` rule | A task rule: a function of the input that says whether the task does this input. A run whose input it rejects is skipped as `not_accepted`. See [accepting an input](../build/tasks.md#accepting-an-input). |
| Date | The date a run is for. Every run has one: its occurrence's or the date its schedule picks, its parent's, the date its start names, or else the task's default date. A function reads it by taking `date: ForDate`. See [dates](../build/dated-tasks.md). |
| Default date | The date a start that names none is for: the task's latest date up to today, in the definition's zone, whose `not_before` has passed; today for a task with no `dates` rule or `not_before`. See [dates](../build/dated-tasks.md#which-date-a-run-is-for). |
| Pipeline | A named group of tasks with their links, needs and schedules. Each task is in exactly one pipeline. See [Pipelines](../build/pipelines.md). |
| Link | `.after(…)` or `.or_after(…)`: when its parents succeed, a run of this task starts in their chain, with their output as its input, adapted by a named `.map` function, or with a fixed `.with_input(value)`. A link is one parent or a join of up to four. See [links](../build/pipelines.md#links-data-flows-from-parent-to-child). |
| `.when` | A rule on one link: the link is taken only when the rule holds for what its parents handed over. Otherwise the child is skipped as `link_not_taken`. See [`.when`](../build/pipelines.md#taking-a-link-only-sometimes-when). |
| `.when_changed()` | On one link: a run it starts is skipped as `parent_output_unchanged` when its parents handed over the same as behind the task's last success through that link for the date. See [only when something changed](../build/pipelines.md#only-when-something-changed). |
| Need | `.needs(…)`: a run goes ahead only if another task has succeeded for the same date, or within a given time; otherwise it is skipped. A need starts nothing. See [needs](../build/pipelines.md#needs-preconditions). |
| Schedule | A named source of runs for one task: its times (`daily_at` or `every`, in the definition's zone), the input it gives, and its rule. Its state, pauses and overrides are stored under its name. See [Schedules](../build/schedules.md). |
| Occurrence | One moment a schedule's times name, with its local time and date. |
| Unless already done | `.unless_already_done()` on a schedule: its times within a date are tries at one piece of work, so an occurrence whose work already succeeded for its date makes no run, or its run is skipped as `already_done`. See [trying until the work is done](../build/schedules.md#trying-until-the-work-is-done). |
| Replacement schedule | A schedule an entry adds with `.instead_on(rule, schedules)`: on a date the named rule is true for, it runs and the schedules the entry adds with `.schedule(…)` make no run, with a reason that names the rule and the replacement. On any other date it makes no run. See [a replacement schedule](../build/schedules.md#a-replacement-schedule). |
| Schedule rule | `.on(…)`: a named function of an occurrence's local date that says whether the schedule runs on it; on a date it is false for, the occurrence makes no run, with a reason that names the function. It can only narrow what the task settings allow. See [deciding each occurrence](../build/schedules.md#deciding-each-occurrence). |
| Date picker | `.for_previous_date()` or `.for_latest_date()` on a schedule: each run is for one of the task's own dates, picked from its `dates` rule, rather than the occurrence's date. See [picking the run's date](../build/schedules.md#picking-the-runs-date). |
| Condition | A check made before a run's first call: its link's `.when`, its `dates` rule, its time functions, `accepts`, `latest_date_only`, its schedule's `.unless_already_done()`, needs and its link's `.when_changed()`. A false condition skips the run, with a reason that names it. See [the order conditions are checked in](../build/pipelines.md#the-order-conditions-are-checked-in). |

## What happens

| Word | Meaning |
| --- | --- |
| Start | Anything that asks for a run. A run records which kind started it: `schedule`, `link`, `person` (the console), `client` (the API or `InAppClient`), `backfill`, or `task` on a run stored by an earlier version's `run.start`. |
| Run | One request to do a task with one input, for one date. It is `queued` or `running` until it ends as `succeeded`, `skipped`, `failed`, `cancelled` or `expired`, with one reason. See [Runs](../operate/runs.md). |
| Call | One invocation of the task's function for a run. A run can have several: another attempt, a wait after `not_ready`, a call cut short by a lost worker. |
| Attempt | A run's attempt number is its failed calls plus one. Only failures count. A run has its task's `retries` plus one attempts. |
| Retry | Another try of a run after a failed call, as the task's `retries` and `retry_on` allow. `run.retries_so_far()` counts them: 0 on the first try. |
| Chain | A run and every run its links started, transitively. Cancelling and retrying act on a chain. See [chains](../build/pipelines.md#chains). |
| First task | The task of the run that began a chain. Its `keep_runs_for` and `keep_chains_at_most` decide how long the chain is kept, and a join's parents must share one. See [chains](../build/pipelines.md#chains). |
| Due time | When a run was due: its occurrence for a scheduled run, the `wait_until` time for a start that sets one, and when it was created for any other run. `run.due_at()` reads it. See [the `Run` value](../build/tasks.md#the-run-value). |
| Same work | Two runs of one task with an equal input and the same date. A start of work already queued joins that run, except that a scheduled occurrence takes over a still-queued run another occurrence made, which then becomes its run; work that has begun waits its turn. Two tries of one task with an equal input never run at once, whatever their dates. See [the same work is done once](../build/pipelines.md#the-same-work-is-done-once). |
| Overlap policy | What happens when a start arrives for the same work: a start of work already queued joins that run, and a start of work that has begun queues one more run, which waits for the first to end. It is the same for every task. See [the same work is done once](../build/pipelines.md#the-same-work-is-done-once). |
| Backfill | Runs a task for each of its dates in a range, one date at a time and in order, stopping at the first failure unless `continue_on_failure`. See [Actions](../operate/actions.md). |
| Event | What downbeat tells the product's `on_event`: a run finished, a worker was lost, a task is overdue or recovered, a schedule dropped occurrences or failed, the database is unreachable. See [Monitoring](../run/monitoring.md). |

## Operating

| Word | Meaning |
| --- | --- |
| Server | The process that fires schedules, runs backfills, delivers events, and serves the API and the console. See [Deploy](../run/deploy.md). |
| Worker | The process that claims runs from the queues it serves and calls their tasks, each call in a child process. |
| Slot | One place in a worker for a run of a queue: a worker with four slots on a queue runs at most four of its runs at once. `DOWNBEAT_QUEUES` sets them. See [Sizing](../run/sizing.md#queues-and-slots). |
| Queue | A named line of runs. Each task names one in its settings, and a worker serves the queues it is given. See [Sizing](../run/sizing.md). |
| Lease | A worker's time-limited claim on a running run, renewed by heartbeats. When a dead worker's lease expires, the server takes the run back. See [Deploy](../run/deploy.md). |
| Pause | An operator's stop on everything, a task, a queue or a schedule. Runs wait; nothing is lost. See [Actions](../operate/actions.md). |
| Override | An operator's note that turns one or more schedules off on one date. See [a dated override](../build/schedules.md#a-dated-override-at-runtime). |
| `check` | Builds the definition and reports every problem, including a pass that decides each schedule's occurrences across the next year through its rule and its task's `dates` rule. See [Testing](../build/testing.md). |
