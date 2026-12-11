# downbeat documentation

Every page, grouped by reader. Each page opens with who it is for and what it gives.

## Build: product developers writing tasks

| Page | Gives you |
| --- | --- |
| [Quick start](build/quick-start.md) | The crate, a first task, a pipeline and a definition, running on your machine. |
| [Tasks](build/tasks.md) | The task function, `TaskData`, how a function ends, accepting an input, the `Run` value, state. |
| [Task settings](build/limits.md) | Queues, timeouts, retries, retry waits and the other settings on a task's pipeline entry, with their defaults. |
| [Dates](build/dated-tasks.md) | The date every run is for, tasks that do one day's work, a task's `dates` rule, its time functions and the date helpers. |
| [Running programs](build/program-tasks.md) | Running another program as one step of a task, or as a task's whole work. |
| [Pipelines](build/pipelines.md) | Links, joins, chains, branches with `.when`, needs, `.with_input`, named `.map` functions, `.when_changed()`, and the same-work rules. |
| [Schedules](build/schedules.md) | `daily_at`, `every`, a schedule's rule (`.on`), picking a run's date, special days and replacement schedules (`.instead_on`), zones, different deployments, late occurrences. |
| [Testing](build/testing.md) | Testing tasks, schedules and chains without a database, and `check`. |

## Run: operators deploying the product

| Page | Gives you |
| --- | --- |
| [Deploy](run/deploy.md) | Roles, processes, service files, TLS at the proxy, shutdown timing, health checks. |
| [Console](run/console.md) | Serving the console and setting up OpenID Connect sign-in. |
| [Sizing](run/sizing.md) | Queues, slots, connections and memory limits. |
| [Upgrades](run/upgrades.md) | Migrations, rolling deploys and what a deploy does to schedules. |
| [Monitoring](run/monitoring.md) | Callbacks, events, logs, and what to alert on. |

## Operate: people handling runs

| Page | Gives you |
| --- | --- |
| [Runs](operate/runs.md) | Reading a run's status and its reason. |
| [Actions](operate/actions.md) | Pausing, overrides, backfills, retrying, starting again, marking as succeeded. |
| [Screens](operate/screens.md) | What each console screen shows and offers. |

## Integrate: other services

| Page | Gives you |
| --- | --- |
| [The API](integrate/api.md) | Calling downbeat from any language: a walkthrough of keys, a first call and a start, and a task's dates. |
| [The Rust client](integrate/rust-client.md) | The `downbeat-client` crate, typed task declarations, and `InAppClient`. |

## Reference: looking something up

| Page | Gives you |
| --- | --- |
| [Glossary](reference/glossary.md) | Every word downbeat uses, with its one meaning. |
| [Command line](reference/cli.md) | Every command of a product binary and its arguments. |
| [Environment](reference/environment.md) | Every setting downbeat reads. |
| [API](reference/api.md) | The API's conventions, every method with its params, result and preview support, the start options and the errors. |

## Engine: contributors

| Page | Gives you |
| --- | --- |
| [Specification](engine/spec.md) | The rules the engine keeps, numbered, with a reason where a rule needs one. |
| [Architecture](engine/architecture.md) | Processes, crates and modules, the data model, the main flows, failure handling, tests. |
| [Performance](engine/performance.md) | What the hot paths cost, how the engine scales, and how to measure them again. |
| [Contributing](../CONTRIBUTING.md) | Setup, checks, tests, code style, migrations. |
| [Security policy](../SECURITY.md) | The threat model and how to report a vulnerability. |
