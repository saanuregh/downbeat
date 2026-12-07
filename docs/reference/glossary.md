# Glossary

For anyone reading the other pages. Each word downbeat uses has one meaning, defined here once with
a link to the page that explains it.

## What the product writes

| Word | Meaning |
| --- | --- |
| Definition | Everything the product tells downbeat: the zone, the state, the settings, the pipelines and `on_event`. Every downbeat process builds it, so it must come out the same in each process of one deployment. See [Tasks](../build/tasks.md#state). |
| Task | A unit of work: a `#[task] async fn` with its input, its output and, for a dated task, its date. Its name is the function's name. See [Tasks](../build/tasks.md). |
| Program task | A task whose work is an outside program: a `#[program] fn` that returns a `Program`. See [program tasks](../build/tasks.md#program-tasks). |
| State | The one value of the product's own, such as connections and clients, that a definition holds and its tasks take as `&State`. It is built once per process, when a task first needs it. See [state](../build/tasks.md#state). |
| Task rules | What a task is and how far it may go, written in its `#[task(…)]` attribute and nowhere else: its limits, its `dates` and `accepts` rules, `if_changed` and `latest_date_only`. Every run obeys them, however it was started. |
| Limit | One task rule about how a run is done, such as `queue`, `timeout`, `attempts` or `one_per`. See [limits](../build/tasks.md#limits). |
| `dates` rule | A task rule: a function of a date, and of the input if the task takes one, that says whether the date is one of the task's and, if so, from when and until when its runs may start. See [a task's dates](../build/tasks.md#a-tasks-dates). |
| `accepts` rule | A task rule: a function of the input that says whether the task does this input. A run whose input it rejects is skipped as `not_accepted`. See [accepting an input](../build/tasks.md#accepting-an-input). |
| Dated task | A task that takes `date: ForDate`. Each of its runs is for one date, which links carry down the chain. See [dated tasks](../build/tasks.md#dated-tasks). |
| Pipeline | A named group of tasks with their links, needs and schedules. Each task is in exactly one pipeline. See [Pipelines](../build/pipelines.md). |
| Link | `.after(…)` or `.or_after(…)`: when its parents succeed, a run of this task starts in their chain, with their output, adapted by `.map`, as its input. A link is one parent or a join of up to four. See [links](../build/pipelines.md#links-data-flows-from-parent-to-child). |
| `.when` | A rule on one link: the link is taken only when the rule holds for what its parents handed over. Otherwise the child is skipped as `link_not_taken`. See [`.when`](../build/pipelines.md#taking-a-link-only-sometimes-when). |
| Need | `.needs(…)`: a run goes ahead only if another task has succeeded for the same date, or within a given time; otherwise it is skipped. A need starts nothing. See [needs](../build/pipelines.md#needs-preconditions). |
| Schedule | A named source of runs for one task: its times (`daily_at` or `every`, in the definition's zone), the input it gives, and its rule. Its state, pauses and overrides are stored under its name. See [Schedules](../build/schedules.md). |
| Occurrence | One moment a schedule's times name, with its local time and date. |
| Schedule rule | `.decide(…)`: a function of an occurrence that says whether it runs and how: skip with a reason, or run, optionally for another date (`.for_date`) and after a delay (`.delayed`). It can only narrow what the task rules allow. See [deciding each occurrence](../build/schedules.md#deciding-each-occurrence). |
| Condition | A check made before a run's first call: its link's `.when`, its `dates` rule, `accepts`, `latest_date_only`, needs and `if_changed`. A false condition skips the run, with a reason that names it. See [the order conditions are checked in](../build/pipelines.md#the-order-conditions-are-checked-in). |

## What happens

| Word | Meaning |
| --- | --- |
| Start | Anything that asks for a run. A run records which kind started it: `schedule`, `link`, `person` (the console), `client` (the API or `InAppClient`), `backfill` or `task` (`run.start`). |
| Run | One request to do a task with one input, and one date for a dated task. It is `queued` or `running` until it ends as `succeeded`, `skipped`, `failed`, `cancelled` or `expired`, with one reason. See [Runs](../operate/runs.md). |
| Call | One invocation of the task's function or program for a run. A run can have several: another attempt, a wait after `not_ready`, a call cut short by a lost worker. |
| Attempt | A run's attempt number is its failed calls plus one. Only failures count. |
| Chain | A run and every run its links started, transitively. Cancelling and retrying act on a chain. See [chains](../build/pipelines.md#chains). |
| Same work | Two runs of one task with an equal input and the same date. A start of work already queued joins that run; work that has begun waits its turn. See [the same work is done once](../build/pipelines.md#the-same-work-is-done-once). |
| Overlap policy | What happens when a start arrives while the same work is running: one more run is queued and waits for the running one to end. It is the same for every task. |
| Backfill | Runs a dated task for each date in a range, one date at a time and in order, stopping at the first failure unless `continue_on_failure`. See [Actions](../operate/actions.md). |
| Event | What downbeat tells the product's `on_event`: a run finished, a worker was lost, a task is overdue or recovered, a schedule dropped occurrences or failed, the database is unreachable, a request was refused. See [Monitoring](../run/monitoring.md). |

## Operating

| Word | Meaning |
| --- | --- |
| Server | The process that fires schedules, runs backfills, delivers events, and serves the API and the console. See [Deploy](../run/deploy.md). |
| Worker | The process that claims runs from the queues it serves and calls their tasks, each call in a child process. |
| Queue | A named line of runs. Each task names one as a limit, and a worker serves the queues it is given. See [Sizing](../run/sizing.md). |
| Lease | A worker's time-limited claim on a running run, renewed by heartbeats. When a dead worker's lease expires, the server takes the run back. See [Deploy](../run/deploy.md). |
| Pause | An operator's stop on everything, a task, a queue or a schedule. Runs wait; nothing is lost. See [Actions](../operate/actions.md). |
| Override | An operator's note that turns one or more schedules off on one date. See [a dated override](../build/schedules.md#a-dated-override-at-runtime). |
| `check` | Builds the definition and reports every problem, including a pass that decides each schedule's occurrences across the next year through its rule and its task's `dates` rule. See [Testing](../build/testing.md). |
