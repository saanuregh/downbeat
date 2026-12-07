# Pipelines

For product developers wiring tasks together. It covers links, joins, chains, conditions, needs,
`if_changed`, and the rules that keep the same work from running twice.

A pipeline is a function that names a group of tasks belonging to one flow, and says for each task
what starts it and on what conditions. It reads from top to bottom as the flow. It may also be a
closure, which can capture a value such as the
[deployment](schedules.md#different-deployments).

```rust
fn market_hours(pipeline: &mut Pipeline<Market>) {
    pipeline.task(fetch_prices).schedule(every(30.minutes()));
    pipeline.task(build_candles).after(fetch_prices);
    pipeline.task(export_csv).after(build_candles);
}

definition.pipeline("market_hours", market_hours);
```

- `Pipeline<Market>` names the definition's [state](tasks.md#state), which `fetch_prices` takes. A
  pipeline of a definition without state is `&mut Pipeline`.
- Every task is named in exactly one pipeline. A task that only people or programs start is named
  too, as a bare `pipeline.task(name);`. `check` fails on a task no pipeline names, and on a task
  named twice.
- A pipeline says nothing about what a task is on its own. Its limits, its dates, its ready time
  and `if_changed` live in its [attribute](tasks.md#limits), because they hold however the task is
  started.
- A false condition ends the run as `skipped`, with a sentence that names the condition, so there
  is always a row that says what happened.

| What starts the task, or holds it back | Written as |
| --- | --- |
| A schedule | `.schedule(daily_at([…]))` or `.schedule(every(…))`, or a list with `.schedules(…)`; see [Schedules](schedules.md) |
| Another task succeeding | `.after(parent)` |
| Another task having done its part | `.needs(task.done_within(…))`, `.needs(task.done_on_same_date())` |
| A test of the input | `.only_if(test)`, a named `fn(&Input) -> bool` |
| An input that changed | `#[task(if_changed)]` on the task |
| The task's own dates, when each is ready, and its latest start | `#[task(dates = rule, not_before = rule, not_after = rule)]` on the task; see [dated tasks](tasks.md#dated-tasks) |

## Links: data flows from parent to child

```rust
pipeline.task(build_candles).after(fetch_prices);
```

- The child starts when the parent succeeds. Its input is the parent's output. The compiler checks
  that the types match.
- A task has one link. A second `.after` does not compile.
- A [dated](tasks.md#dated-tasks) child is for its parent's date. Its dates are its own: it does not
  take its parent's `dates` rule, so name the same rule on it when it has the same dates.
- To react to a failure, such as paging someone, write an `on_event` callback; see
  [Monitoring](../run/monitoring.md).

### Adapting with `.map`

When the child wants a different shape, the link adapts the parent's output with `.map`. Nothing
is converted silently.

```rust
pipeline.task(send_summary).after(build_candles.map(|c: Candles| Summary { date: c.date }));
pipeline.task(refresh_cache).after(build_candles.map(|_| ()));   // a child with no input
```

### Joins: several parents

A task with several parents lists them as a tuple (up to four) and receives a tuple. It starts when
all of them have succeeded in the same chain.

```rust
#[task]
async fn day_report(run: Run, (prices, candles): (Prices, Candles)) -> TaskResult<()> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(())
}

pipeline.task(day_report).after((fetch_prices, build_candles));
pipeline.task(day_digest).after((fetch_prices, build_candles).map(|(p, _)| p.date));
```

## Chains

A **chain** is one starting run and every run it leads to through links.

- A run that a schedule, a person, a program, a backfill or `run.start` starts begins a new chain.
- A linked child belongs to its parent's chain, and so does a step a person retries.
- "All parents" in a join means all parents *in this chain*. `check` rejects a join whose parents
  share no first task, because they could never end in the same chain.
- When several tasks should start together, give them a common first task. One that does no real
  work is one line: `async fn start_of_day(run: Run, date: ForDate) -> TaskResult<()> { Ok(()) }`.
- A link may cross into another pipeline. The child belongs to its own pipeline and to its
  parent's chain.
- A child is created at most once per chain.
- A chain's history is kept and pruned as a whole, by the first task's `keep_runs_for` and
  `keep_runs_at_most`.

## When a run ends

Every way a run can end goes through one routine, in one database transaction, under a lock on its
chain. It records the ending and, when the run succeeded, creates the children that wait only for
it: a child starts once every parent has succeeded. A run that was skipped, failed, cancelled or
expired starts no child.

No child is created when:

- the chain was cancelled;
- the run that ended was started "without children";
- the child already has a run in this chain; or
- a parent still has an unfinished run in this chain.

A skip stops a chain: nothing follows it. That is why a function with nothing to do returns `skip`,
not an empty `Ok`.

A child is created knowing only its parents' run ids. Its input is built in the worker just before
it first runs, through the link's `map`. A child of a dry run is a dry run too.

## Branching with `only_if`

A branch is a named condition on the child. The child is started, tests its input, and either does
its work or is skipped with the condition's name.

```rust
fn some_refreshes_failed(report: &RefreshReport) -> bool {
    report.failed > 0
}

pipeline.task(notify_users).after(refresh_tokens).only_if(some_refreshes_failed);
```

- The condition is a named function of the input, `fn(&Input) -> bool`. Its name is the
  condition's name, so `check`, the console and the skip reason can show it. A closure or a
  function pointer (`is_positive as fn(&u32) -> bool`) is a `check` problem, as it is for a date
  rule. A generic function is named without its type arguments: `is_nonzero::<u32>` is
  `is_nonzero`.
- The skipped run's reason names the condition: "condition 'some_refreshes_failed' was false".
- Two children with opposite conditions make an if and an else.
- The test runs in the worker process itself, like a link's `map`, so it must be quick and depend
  only on the input. A panic fails the run as `panic`. One that hangs fails the run at the task's
  timeout but holds a worker thread until it returns. One that aborts stops the worker.
- For one run per item of a list, call [`run.start`](tasks.md#starting-other-tasks) once per item.

## Needs: preconditions

A need says "this task is only worth running if that other task has done its part". It starts
nothing. A run whose need is not met ends as `skipped` (`need_not_met`), with a reason that names
the needed task.

```rust
pipeline.task(daily_report).schedule(daily_at(["16:00"])).needs(fetch_prices.done_on_same_date());

pipeline.task(sync_accounts).needs(refresh_token.done_within(18.hours()));
```

| Form | For a needed task that | Met when |
| --- | --- | --- |
| `task.done_on_same_date()` | is [dated](tasks.md#dated-tasks), as is this task | It has succeeded for this run's date, for any input; or the date is not one of its dates, so there is nothing to wait for. |
| `task.done_within(duration)` | takes no input | It has succeeded within that time, outside a backfill. A run in a backfill's chain does not count, because a backfill redoes past dates. |

- `done_within` compiles only for a task with no input.
- `done_on_same_date` on a task that is not dated, or on a need for one, is a `check` problem.
- A task cannot need itself.

| Situation | Use |
| --- | --- |
| B exists to process what A produced | A link |
| B has its own trigger, but is pointless or wrong unless A has done its part | A need |
| A is outside the product, such as a file someone uploads | Neither: B looks for its input and returns `not_ready` or `skip` |

## Only when something changed

```rust
#[task(if_changed)]
async fn build_candles(_run: Run, prices: Prices) -> TaskResult<Candles> {
    Ok(Candles { date: prices.date, rows: prices.count })
}

pipeline.task(build_candles).after(fetch_prices);
```

`#[task(if_changed)]` skips a run whose input equals the input this task last succeeded on, as
`input_unchanged`. Since a child's input is its parent's output, it reads as "only when the parent
produced something new".

- "Equal" is decided by `TaskData`. A `not_compared` field, such as a timestamp, does not defeat it.
- It compares with the last *success*. An input that changes and changes back is processed again,
  and a task whose last run failed gets another turn on the same input.
- For a dated task it compares only within the run's date.
- For a task with `one_per = field`, it compares with the last success for the same value of that
  field.
- It applies only to runs a schedule or a link started. A run that a person or program starts,
  retries or backfills does the work.
- `if_changed` on a function with no input fails to compile. `check` rejects it on a task whose
  input type is `()`.

## The order conditions are checked in

Conditions are checked once, before the function is first called:

1. The task's own dates: a date its `dates` rule turns off skips the run (`date_off`); a date whose
   latest start by its `not_after` rule has passed ends it as `expired`, and that is checked again
   before every later call; a date its `not_before` rule says is not ready sends it back to the
   queue until it is.
2. `only_if` conditions, in the order written. The first false one skips the run.
3. `latest_date_only`, for a dated task.
4. Needs, in the order written.
5. `if_changed`.

- This order holds whatever order the pipeline writes them in.
- A run started with `ignore_conditions` skips all of them. Its linked children check their own
  conditions, except a `dates`, `not_before` or `not_after` rule they name as it does, so a
  pipeline forced on a date its calendar turns off runs to the end.
- Once the function has been called, the conditions are never checked again for that run, so a
  run that has begun is never skipped halfway through.

## The same work is done once

Two runs are **the same work** when they are for the same task with an equal input, as `TaskData`
compares it, and for the same date. A task with no input has one kind of work. Two rules apply to
every task, with nothing to write:

1. **The same work is never queued twice.** A request for work that already has a run which has
   not begun joins that run, and nothing is added. A run has begun once its function has been
   called. The run keeps the higher priority and the later due time of the two.
2. **The same work never runs twice at once.** A run takes its *turn* when its function is first
   called, and keeps it until the run ends, through every attempt and every wait. Another run for
   the same work waits its turn.

Together they give what a request during a run should get: one more run, after the current one.
Requests with different inputs do not affect each other.

| Task | What happens |
| --- | --- |
| A refresh every 30 seconds, no input, whose run is slow | Runs never overlap or pile up. One run waits behind the slow one. |
| A dated daily task | Each date is its own work. Yesterday's run, still waiting, does not affect today's. |
| A daily task with no input, still waiting when the next day's occurrence arrives | Today's run waits until yesterday's ends. Make the task dated to treat days separately. |
| The same report requested twice by mistake | One run if the first has not begun; otherwise one more run after it. Use an idempotency key for an exact guarantee; see [the API](../integrate/api.md). |

**Rule 1 does not apply** to a deliberate run: a linked child, a backfill run, a retry by a person,
and a request made with `even_if_queued`, `dry_run`, `without_children`, `ignore_conditions`,
`wait_until` or a timeout.

- A scheduled request that joins is not a run. The calendar shows its occurrence as skipped, naming
  the run it joined, for two days.
- The calendar finds an occurrence's run by its due time. A run that a later request joined has
  that request's due time, so the occurrence it was created for shows no run. When the later
  request is the schedule's next occurrence, the run shows there; when it is a person's or a
  program's start, such as Run now, it shows under no occurrence.

**Rule 2 has no exceptions.** One limit widens it:

- `one_per = field` makes each value of that field one turn. A task with no input already runs
  one at a time, because all its runs are the same work.
- A run waiting its turn shows `queued_because = waiting_turn`. Waiting counts toward
  `give_up_after`.
- A run holds its turn while it waits, so a task that returns `not_ready` and takes turns holds back
  its other runs.
- Runs waiting their turn have no promised order.

The exact rules are in [section 5 of the specification](../engine/spec.md#5-the-same-work-rules).
