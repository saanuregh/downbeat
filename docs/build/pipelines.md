# Pipelines

For product developers wiring tasks together. It covers links, joins, several links with
`.or_after`, `.when` and branches, a fixed input with `.with_input`, chains, what happens when a run
ends, needs, `.when_changed()`, the order conditions are checked in, and the rules that keep the
same work from running twice. Its words are defined in the [glossary](../reference/glossary.md).

A pipeline is a function that names a group of tasks belonging to one flow, and says for each task
what starts it, on what conditions, and the task's [settings](limits.md). It reads from top to
bottom as the flow. It may also be a closure, which can capture a value such as the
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
- A task's [settings](limits.md), such as `.queue(…)`, `.timeout(…)` and its `dates` and
  `accepts` rules, are written on its entry too. They bind every start, however the task is
  started, because a task is in exactly one pipeline. What a link says, such as `.when` and
  `.when_changed()`, binds only the runs that link starts.
- A false condition ends the run as `skipped`, with a sentence that names the condition, so there
  is always a row that says what happened.

| What starts the task, or holds it back | Written as |
| --- | --- |
| A schedule | `.schedule(…)` with one schedule, such as `daily_at(…)` or `every(…)`, or a list of them; see [Schedules](schedules.md) |
| Other times on some days | `.instead_on(rule, schedules)`, a named `fn(NaiveDate) -> bool`; see [a replacement schedule](schedules.md#a-replacement-schedule) |
| Another task succeeding | `.after(parent)`, and `.or_after(other)` for each other link |
| A test of what one link's parents handed over | `.after(parent.when(rule))`, a named `fn(&Output) -> bool` |
| Another task having done its part | `.needs(task.done_within(…))`, `.needs(task.done_on_same_date())` |
| A test of the input | `.accepts(rule)`, a named `fn(&Input) -> bool`; see [accepting an input](tasks.md#accepting-an-input) |
| Parents that handed over something new | `.after(parent.when_changed())`; see [only when something changed](#only-when-something-changed) |
| The task's own dates | `.dates(rule)`; see [a task's dates](dated-tasks.md#a-tasks-dates) |
| When each date is ready, and its latest start | `.not_before(f)`, `.start_by(f)`, `.finish_by(f)`; see [when a date's run may start](dated-tasks.md#when-a-dates-run-may-start) |
| Nothing, in this deployment | `.off_if(condition, reason)`; see [different deployments](schedules.md#different-deployments) |

## Links: data flows from parent to child

```rust
pipeline.task(build_candles).after(fetch_prices);
```

- The child starts when the parent succeeds. Its input is the parent's output. The compiler checks
  that the types match.
- A task's first link is `.after`; each further link is `.or_after`, and a second `.after` does
  not compile. See [several links](#several-links-or_after).
- A child is for its parent's [date](dated-tasks.md). Its dates are its own: it does not
  take its parent's `dates` rule, so name the same rule on it when it has the same dates.
- To react to a failure, such as paging someone, write an `on_event` callback; see
  [Monitoring](../run/monitoring.md).

### Adapting with `.map`, or a fixed input with `.with_input`

When the child wants a different shape, the link adapts the parent's output with `.map(function)`,
a named function from what the parents handed over to the child's input. When the child wants the
same input whatever the parents returned, the link gives it with `.with_input(value)`, whose type is
the child's input. Nothing is converted silently, except that a child with no input follows any
parent, join or `.when` as it is: there is nothing to hand over, and a `.when` rule still tests what
the parents handed over.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Rebuild {
    full: bool,
}

#[task]
async fn rebuild_index(request: Rebuild) -> TaskResult<()> {
    let _ = request;
    Ok(())
}

fn summary_of(candles: Candles) -> Summary {
    Summary { date: candles.date }
}

pipeline.task(send_summary).after(build_candles.map(summary_of));
pipeline.task(refresh_cache).after(build_candles);   // a child with no input
pipeline.task(rebuild_index).after(build_candles.with_input(Rebuild { full: true }));
```

- `check` refuses a `.map` closure, a function pointer, a reference or a box, because `check` and
  the console show the function's name.
- A link has `.map` or `.with_input`, not both: the second does not compile.

### Joins: several parents

A task with several parents lists them as a tuple (up to four) and receives a tuple. It starts when
all of them have succeeded in the same chain.

```rust
#[task]
async fn day_report(run: Run, (prices, candles): (Prices, Candles)) -> TaskResult<()> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(())
}

fn date_of((prices, _): (Prices, Candles)) -> NaiveDate {
    prices.date
}

pipeline.task(day_report).after((fetch_prices, build_candles));
pipeline.task(day_digest).after((fetch_prices, build_candles).map(date_of));
```

### Several links: `.or_after`

A task that follows any one of several parents lists its first link with `.after` and each other
with `.or_after`. Here each exchange's candles have their own schedule, and the rollup follows
whichever ends:

```rust
#[task]
async fn nse_candles() -> TaskResult<Candles> {
    Ok(Candles { date: NaiveDate::MIN, rows: 1 })
}

#[task]
async fn bse_candles() -> TaskResult<Candles> {
    Ok(Candles { date: NaiveDate::MIN, rows: 1 })
}

#[task]
async fn roll_up_candles(candles: Candles) -> TaskResult<()> {
    let _ = candles;
    Ok(())
}

pipeline.task(nse_candles).schedule(daily_at(time!("17:00")));
pipeline.task(bse_candles).schedule(daily_at(time!("17:15")));
pipeline.task(roll_up_candles).after(nse_candles).or_after(bse_candles);
```

- Each link is one parent or a join, with its own `.when`, `.map` or `.with_input`, and
  `.when_changed()`, and the compiler checks each against the child's input on its own.
- When a run succeeds, each link that names its task creates the child in that run's chain, once
  all the link's parents have succeeded there. Each chain creates its own child, with its own input:
  above, the NSE chain and the BSE chain each roll up once. Runs of two chains are never merged,
  and [rule 2](#the-same-work-is-done-once) still runs the same work one at a time.
- Links of one child must not overlap: a task is a parent in at most one of them, and no task
  leads to the parents of two of them, such as `.after(a).or_after(b)` where `b` follows `a`,
  because one chain could then create the child twice; see [Check](testing.md#check). Alternative
  links start from different first tasks, such as the two schedules above. To wait for both
  instead, join them.

### Taking a link only sometimes: `.when`

`.when(rule)` on a link's parents takes the link only when `rule` holds for what they handed over.
It comes before `.map` or `.with_input`, and `.map` then sees only what passed.

```rust
fn has_rows(candles: &Candles) -> bool {
    candles.rows > 0
}

pipeline.task(send_summary).after(build_candles.when(has_rows).map(summary_of));
pipeline.task(refresh_cache).after(build_candles.when(has_rows));   // a child with no input
```

- The rule is a named `fn(&Output) -> bool` of the parent's output, or of the tuple of a join's
  outputs. `check` refuses a closure, a function pointer, a reference or a box, because the skip
  reason and the console show its name.
- It runs in the worker when the child is prepared, under the child's timeout, before `.map` and
  before [every other condition](#the-order-conditions-are-checked-in). No product code runs when
  the child is created.
- A false rule ends the child as `skipped` (`link_not_taken`), with the reason "Skipped: after
  build_candles, has_rows was false." A skip stops the chain there.
- A panic in `.when` or `.map` fails the child as `panic`; the parent is untouched.
- Only a link calls `.when`; any other start, such as a person's, does not.
- Retrying a child that ended before it was prepared, such as one that `.when` skipped, tests its
  link again.

### `accepts` or `.when`?

Both skip a run whose data is not worth working on. Ask: would any other start with this input,
such as a person's or a program's, also be wrong?

- Yes: it is the task's own rule. Write `.accepts(rule)` on the task's entry, which binds every start; see
  [accepting an input](tasks.md#accepting-an-input).
- No: it is about this link only. Write `.when(rule)` on the link, which no other start, schedule
  or link sees.

## Chains

A **chain** is one starting run and every run it leads to through links. The starting run's task
is the chain's **first task**.

- A run that a schedule, a person, a program or a backfill starts begins a new chain.
- A linked child belongs to its parent's chain, and so does a step a person retries.
- "All parents" in a join means all parents *in this chain*. `check` rejects a join whose parents
  share no first task, because they could never end in the same chain.
- When several tasks should start together, give them a common first task. One that does no real
  work is one line: `async fn start_of_day(run: Run, date: ForDate) -> TaskResult<()> { Ok(()) }`.
- A link may cross into another pipeline. The child belongs to its own pipeline and to its
  parent's chain.
- A child is created at most once per chain, through the one link whose parents are in the chain.
- A chain's history is kept and pruned as a whole, by the first task's `keep_runs_for` and
  `keep_chains_at_most`.

## When a run ends

When a run succeeds, each child whose link it completes starts: a child starts once every parent
of its link has succeeded in the chain. A run that was skipped, failed, cancelled or expired starts
no child. The engine records the ending and creates the children in one step; the exact rules are
in [section 7 of the specification](../engine/spec.md#7-links-and-chains).

No child is created when:

- the chain was cancelled;
- the run that ended was started "without children";
- the chain is a dry run and the child's task does not take `DryRun`;
- the child already has a run in this chain; or
- a parent still has an unfinished run in this chain.

A skip stops a chain: nothing follows it. That is why a function with nothing to do returns `skip`,
not an empty `Ok`.

A child's input is built in the worker just before it first runs: the link's `.when`, then its
`.map` or `.with_input`. A child of a dry run is a dry run too, so a dry run creates only the children whose task
takes `DryRun` ([dry runs](tasks.md#dry-runs)). The chain view says why it left out the others, and
every task below them.

## Branching

An if and an else are two children whose links test the parent's output with opposite
[`.when`](#taking-a-link-only-sometimes-when) rules. Both children are created; the one whose rule
is false is skipped as `link_not_taken`, so the chain shows the branch not taken.

```rust
fn some_refreshes_failed(report: &RefreshReport) -> bool {
    report.failed > 0
}

fn every_refresh_succeeded(report: &RefreshReport) -> bool {
    report.failed == 0
}

#[task]
async fn record_success(report: RefreshReport) -> TaskResult<()> {
    let _ = report;
    Ok(())
}

pipeline.task(notify_users).after(refresh_tokens.when(some_refreshes_failed));
pipeline.task(record_success).after(refresh_tokens.when(every_refresh_succeeded));
```

- A person can still start `notify_users` with any report, because only a link calls `.when`.
  A test that every start must obey is the task's own
  [`accepts`](tasks.md#accepting-an-input); see [`accepts` or `.when`?](#accepts-or-when).

## Needs: preconditions

A need says "this task is only worth running if that other task has done its part". It starts
nothing. A run whose need is not met ends as `skipped` (`need_not_met`), with a reason that names
the needed task.

```rust
pipeline.task(daily_report).schedule(daily_at(time!("16:00"))).needs(fetch_prices.done_on_same_date());

pipeline.task(sync_accounts).needs(refresh_token.done_within(18.hours()));
```

| Form | For a needed task that | Met when |
| --- | --- | --- |
| `task.done_on_same_date()` | is any task | It has succeeded for this run's date, for any input; or the date is not one of its dates, so there is nothing to wait for. |
| `task.done_within(duration)` | takes no input | It has succeeded within that time, outside a backfill. A run in a backfill's chain does not count, because a backfill redoes past dates. |

- `done_within` compiles only for a task with no input.
- A dry run's success does not meet a need, because it did none of the work.
- A task cannot need itself; `check` reports it.

| Situation | Use |
| --- | --- |
| B exists to process what A produced | A link |
| B has its own trigger, but is pointless or wrong unless A has done its part | A need |
| A is outside the product, such as a file someone uploads | Neither: B looks for its input and returns `not_ready` or `skip` |

## Only when something changed

```rust
#[task]
async fn build_candles(prices: Prices) -> TaskResult<Candles> {
    Ok(Candles { date: prices.date, rows: prices.count })
}

pipeline.task(build_candles).after(fetch_prices.when_changed());
```

`.when_changed()` on a link skips a run that link started when the parents handed over what they
handed over behind the child's last success through the same link for the run's date, as
`parent_output_unchanged`. It reads as "only when the parent produced something new", whatever the
child's input: a child linked with `.after(fetch_prices.with_input(Rebuild { full: true }).when_changed())`
always takes the same input, and runs only when the prices changed.

- It is the link's last word, after `.when`, `.map` or `.with_input`, and works on a join too:
  `.after((fetch_prices, build_candles).when_changed())` compares both outputs.
- "The same" is decided by each parent's output type, as `TaskData` compares an input. A
  [`not_compared`](tasks.md#inputs-outputs-and-taskdata) field, such as a timestamp, does not
  make an output differ.
- It compares with the last *success* through that link. An output that changes and changes back is
  processed again, and a child whose last run failed tries again. A dry run's success does not
  count, and neither does a success through the child's other links.
- It compares only within the run's [date](dated-tasks.md).
- For a task with `.one_at_a_time_per("field")`, it compares with the last success for the same
  value of that field.
- It applies only to runs its link starts. A run that a schedule, a person or a program starts,
  retries or backfills does the work.
- When the earlier success's parent runs are no longer kept, it counts as changed.
- For a schedule whose later times only try again once the work is done, use
  [`.unless_already_done()`](schedules.md#trying-until-the-work-is-done) on the schedule instead: it counts a
  success of any start, and leaves links alone.

## The order conditions are checked in

Conditions are checked once, before the function is first called:

1. For a linked run, its link's `.when`. A false one skips the run (`link_not_taken`).
2. The task's `dates` rule: a date it is false for skips the run (`date_off`).
3. The task's window: a run whose latest start (its `start_by`, its `finish_by` less one call, or
   its `start_within` after it became due) has passed ends as `expired`, and that is checked again
   before every later call; a date whose `not_before` has not come sends it back to the queue until
   it has.
4. The task's `accepts` rule. A false one skips the run (`not_accepted`).
5. `latest_date_only`.
6. For a run its schedule started, the schedule's
   [`.unless_already_done()`](schedules.md#trying-until-the-work-is-done): the same work already succeeded
   for the date skips the run (`already_done`).
7. Needs, in the order written.
8. For a run its link started, the link's `.when_changed()`: what the parents handed over is
   the same as behind the last success through that link for the date skips the run
   (`parent_output_unchanged`).

- This order holds whatever order the pipeline writes them in.
- A run started with `ignore_conditions` skips all of them. Every later run of its chain skips
  its own task's [`dates` rule and time functions](dated-tasks.md) and checks the rest, so a
  pipeline forced on a
  date its calendar turns off, or past its latest start, runs to the end unless another condition
  stops a task.
- Once the function has been called, the conditions are never checked again for that run, so a
  run that has begun is never skipped halfway through.

## The same work is done once

Two runs are **the same work** when they are for the same task with an equal input, as `TaskData`
compares it, and for the same date. A task with no input has one kind of work for each date. Two
rules apply to
every task, with nothing to write:

1. **The same work is never queued twice.** A request for work that already has a run which has
   not begun joins that run, and nothing is added. A run has begun once its function has been
   called. The run keeps the higher priority and the later due time of the two.
2. **The same work never runs twice at once.** Once a run's function has been called, another run
   of the same work waits until that run ends, through every attempt and every wait of the first.
   Nor do two tries of one task with an equal input run at the same moment, whatever their dates:
   a run waits while another date's try is running, but not while that run only waits.

Together they give what a request during a run should get: one more run, after the current one.
That is downbeat's [overlap policy](../reference/glossary.md#what-happens), the same for every task.
Requests with different inputs do not affect each other.

The same work merges only while it is queued, not once ever: a request after its run has begun
makes one more run. To do something once for a key, start it with an
[idempotency key](../integrate/api.md#idempotency); to skip an input that has not changed since
the last success, use [`.when_changed()`](#only-when-something-changed) on a link.

| Task | What happens |
| --- | --- |
| A refresh every 30 seconds, no input, whose run is slow | Runs never overlap or pile up. One run waits behind the slow one. |
| A daily task, still waiting when the next day's occurrence arrives | Each date is its own work: today's run does not join yesterday's, and does not wait for it while yesterday's only waits. It waits only while one of yesterday's tries is running. |
| The same report requested twice by mistake | One run if the first has not begun; otherwise one more run after it. Use an idempotency key for an exact guarantee; see [the API](../integrate/api.md). |

**Rule 1 does not apply** to a deliberate run: a linked child, a backfill run, a retry by a person,
and a request made with `even_if_queued`, `dry_run`, `without_children`, `ignore_conditions`,
`wait_until` or a timeout.

- A scheduled request that joins is not a run. The calendar shows its occurrence as skipped, naming
  the run it joined, for two days.
- A scheduled request for work whose run another scheduled occurrence queued, and no worker has
  claimed yet, takes that run over when it is due no earlier: the run becomes the later
  occurrence's, with its due time and window, and the calendar shows the earlier occurrence as
  skipped, naming the later one ([several schedules](schedules.md#several-schedules-for-one-task)).
  A run that may already start keeps its start.
- A scheduled run that another start joined, such as Run now, or a later occurrence after a
  worker claimed it, no longer shows under the occurrence it was created for, because the join
  keeps the later due time.

**Rule 2 has no exceptions.** One setting widens it:

- `.one_at_a_time_per("field")` makes every run with the same value of that field wait for the others, whatever
  the rest of its input and whatever its date. A task with no input already runs one try at a
  time.
- A run that waits for this rule shows `queued_because = waiting_turn`. Waiting counts toward
  `start_within`.
- A run that has begun keeps holding back the same work while it waits, such as after
  `not_ready`, but not the same task and input for another date: that waits only while a try runs.
- Runs waiting for the same work have no promised order.

The exact rules are in [section 5 of the specification](../engine/spec.md#5-the-same-work-rules).
