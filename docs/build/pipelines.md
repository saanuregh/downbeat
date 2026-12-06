# Pipelines

For product developers wiring jobs together. It covers links, joins, chains, conditions, needs,
`if_changed`, and the rules that keep the same work from running twice.

A pipeline is a function that names a group of jobs belonging to one flow, and says for each job
what starts it and on what conditions. It reads from top to bottom as the flow.

```rust
fn market_hours(pipeline: &mut Pipeline) {
    pipeline.job(fetch_prices).schedule(every(30.minutes()));
    pipeline.job(build_candles).after(fetch_prices);
    pipeline.job(export_csv).after(build_candles);
}

definition.pipeline("market_hours", market_hours);
```

- Every job is named in exactly one pipeline. A job that only people or programs start is named
  too, as a bare `pipeline.job(name);`. `check` fails on a job no pipeline names, and on a job
  named twice.
- A pipeline says nothing about what a job is on its own. Its policies, its dates, its ready time
  and `if_changed` live in its [attribute](jobs.md#policies), because they hold however the job is
  started.
- A false condition ends the run as `skipped`, with a sentence that names the condition, so there
  is always a row that says what happened.

| What starts the job, or holds it back | Written as |
| --- | --- |
| A schedule | `.schedule(daily_at([…]))` or `.schedule(every(…))`, or a list with `.schedules(…)`; see [Schedules](schedules.md) |
| Another job succeeding | `.after(parent)` |
| Another job ending in any way, such as failing | `.after_ended(parent)` |
| Another job having done its part | `.needs(job.done_for(…))`, `.needs(job.done_within(…))`, `.needs(job.done_on_same_date())` |
| A test of the input | `.only_if(test)`, a named `fn(&Input) -> bool` |
| An input that changed | `#[job(if_changed)]` on the job |
| The job's own dates, when each is ready, and its latest start | `#[job(dates = rule, not_before = rule, not_after = rule)]` on the job; see [dated jobs](jobs.md#dated-jobs) |

## Links: data flows from parent to child

```rust
pipeline.job(build_candles).after(fetch_prices);
```

- The child's input is the parent's output. The compiler checks that the types match.
- A job has one link. A second `.after` does not compile.
- A [dated](jobs.md#dated-jobs) child is for its parent's date.

| Link | The child starts when the parent | The child's input |
| --- | --- | --- |
| `.after(parent)` | Succeeded | The parent's output |
| `.after_ended(parent)` | Ended in any way: succeeded, skipped, failed, cancelled, expired | `Ended<T>`: `Succeeded(T)`, `Skipped(reason)`, `Failed(Failure)`, `Cancelled(reason)`, `Expired(reason)` |

- `Failure` has `job`, `run_id`, `failed_because` (a `FailedBecause` such as `Error`, `Timeout` or
  `Crash`) and `reason`.
- A parent counts as failed only for good, with its attempts used up.
- A child that should act only on a failure matches `Ended::Failed` and skips otherwise:

```rust
#[job]
async fn page_oncall(_run: Run, ended: Ended<RefreshReport>) -> JobResult<()> {
    let Ended::Failed(failure) = ended else { return skip("refresh_tokens did not fail") };
    eprintln!("{} failed: {}", failure.job, failure.reason);
    Ok(())
}

pipeline.job(page_oncall).after_ended(refresh_tokens);
```

A job that reacts to the failure of many jobs, such as paging someone, is better written as an
`on_event` callback; see [Monitoring](../run/monitoring.md).

### Adapting with `.map`

When the child wants a different shape, the link adapts the parent's output with `.map`. Nothing
is converted silently.

```rust
pipeline.job(send_summary).after(build_candles.map(|c: Candles| Summary { date: c.date }));
pipeline.job(refresh_cache).after(build_candles.map(|_| ()));   // a child with no input
```

### Joins: several parents

A job with several parents lists them as a tuple (up to four) and receives a tuple. It starts when
all of them have succeeded in the same chain.

```rust
#[job]
async fn day_report(run: Run, (prices, candles): (Prices, Candles)) -> JobResult<()> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(())
}

pipeline.job(day_report).after((fetch_prices, build_candles));
pipeline.job(day_digest).after((fetch_prices, build_candles).map(|(p, _)| p.date));
```

`.after_ended` takes one parent.

## Chains

A **chain** is one starting run and every run it leads to through links.

- A run that a schedule, a person, a program, a backfill or `run.start` starts begins a new chain.
- A linked child belongs to its parent's chain, and so does a step a person retries.
- "All parents" in a join means all parents *in this chain*. `check` rejects a join whose parents
  share no first job, because they could never end in the same chain.
- When several jobs should start together, give them a common first job. One that does no real
  work is one line: `async fn start_of_day(run: Run, date: ForDate) -> JobResult<()> { Ok(()) }`.
- A link may cross into another pipeline. The child belongs to its own pipeline and to its
  parent's chain.
- A child is created at most once per chain.
- A chain's history is kept and pruned as a whole, by the first job's `keep_runs_for` and
  `keep_runs_at_most`.

## When a run ends

Every way a run can end goes through one routine, in one database transaction, under a lock on its
chain. It records the ending and creates the children that the ending starts:

| Parent ended as | `.after` children | `.after_ended` children |
| --- | --- | --- |
| Succeeded | Start, once every parent has succeeded | Start |
| Skipped | | Start |
| Failed | | Start |
| Cancelled | | Start |
| Expired | | Start |

No child is created when:

- the chain was cancelled;
- the run that ended was started "without children";
- the child already has a run in this chain; or
- a parent still has an unfinished run in this chain.

A skip stops a chain: nothing linked with `.after` follows it. That is why a function with nothing
to do returns `skip`, not an empty `Ok`.

A child is created knowing only its parents' run ids. Its input is built in the worker just before
it first runs, through the link's `map`. A child of a dry run is a dry run too.

## Branching with `only_if`

A branch is a named condition on the child. The child is started, tests its input, and either does
its work or is skipped with the condition's name.

```rust
fn some_refreshes_failed(report: &RefreshReport) -> bool {
    report.failed > 0
}

pipeline.job(notify_users).after(refresh_tokens).only_if(some_refreshes_failed);
```

- The condition is a named function of the input, `fn(&Input) -> bool`. Its name is the
  condition's name, so `check`, the console and the skip reason can show it. A closure or a
  function pointer (`is_positive as fn(&u32) -> bool`) is a `check` problem, as it is for a date
  rule. A generic function is named without its type arguments: `is_nonzero::<u32>` is
  `is_nonzero`.
- The skipped run's reason names the condition: "condition 'some_refreshes_failed' was false".
- Two children with opposite conditions make an if and an else.
- The test runs in the worker process itself, like a link's `map`, so it must be quick and depend
  only on the input. A panic fails the run as `panic`. One that hangs fails the run at the job's
  timeout but holds a worker thread until it returns. One that aborts stops the worker.
- For one run per item of a list, call [`run.start`](jobs.md#starting-other-jobs) once per item.

## Needs: preconditions

A need says "this job is only worth running if that other job has done its part". It starts
nothing.

```rust
pipeline.job(daily_report).schedule(daily_at(["16:00"])).needs(fetch_prices.done_on_same_date().or_wait());

pipeline.job(send_statement).needs(sync_account.done_for(|statement: &Statement| statement.account));

pipeline.job(sync_accounts).needs(refresh_token.done_within(18.hours()));
```

| Form | For a needed job that | Met when |
| --- | --- | --- |
| `job.done_for(\|input\| …)` | takes an input | It has ever succeeded for exactly the input the closure returns, given this run's input. The compiler checks the types. |
| `job.done_on_same_date()` | is [dated](jobs.md#dated-jobs), as is this job | It has succeeded for this run's date, for any input; or the date is not one of its dates, so there is nothing to wait for. |
| `job.done_within(duration)` | takes no input | It has succeeded within that time, outside a backfill. A run in a backfill's chain does not count, because a backfill redoes past dates. |

If the need is not met:

| Written | The run |
| --- | --- |
| Nothing more (the default) | Ends as `skipped` (`need_not_met`) |
| `.or_wait()` | Goes back to the queue and is checked again every `recheck_every`, until `give_up_after` |
| `.or_fail()` | Ends as `failed` (`need_not_met`) |

- `done_within` compiles only for a job with no input. `done_for` compiles on any job, but `check`
  rejects it on a job with no input.
- `done_on_same_date` on a job that is not dated, or on a need for one, is a `check` problem.
- A job cannot need itself.

| Situation | Use |
| --- | --- |
| B exists to process what A produced | A link |
| B has its own trigger, but is pointless or wrong unless A has done its part | A need |
| A is outside the product, such as a file someone uploads | Neither: B looks for its input and returns `not_ready` or `skip` |

## Only when something changed

```rust
#[job(if_changed)]
async fn build_candles(_run: Run, prices: Prices) -> JobResult<Candles> {
    Ok(Candles { date: prices.date, rows: prices.count })
}

pipeline.job(build_candles).after(fetch_prices);
```

`#[job(if_changed)]` skips a run whose input equals the input this job last succeeded on, as
`input_unchanged`. Since a child's input is its parent's output, it reads as "only when the parent
produced something new".

- "Equal" is decided by `JobData`. A `not_compared` field, such as a timestamp, does not defeat it.
- It compares with the last *success*. An input that changes and changes back is processed again,
  and a job whose last run failed gets another turn on the same input.
- For a dated job it compares only within the run's date.
- For a job with `one_per = field`, it compares with the last success for the same value of that
  field.
- It applies only to runs a schedule or a link started. A run that a person or program starts,
  retries or backfills does the work.
- `if_changed` on a function with no input fails to compile. `check` rejects it on a job whose
  input type is `()`.

## The order conditions are checked in

Conditions are checked once, before the function is first called:

1. The job's own dates: a date its `dates` rule turns off skips the run (`date_off`); a date whose
   latest start by its `not_after` rule has passed ends it as `expired`, and that is checked again
   before every later call; a date its `not_before` rule says is not ready sends it back to the
   queue until it is.
2. `only_if` conditions, in the order written. The first false one skips the run.
3. `latest_date_only`, for a dated job.
4. Needs, in the order written.
5. `if_changed`.

- This order holds whatever order the pipeline writes them in.
- A run started with `ignore_conditions` skips all of them. Its linked children check their own
  conditions, except a dates rule they share with it, so a pipeline forced on a date its calendar
  turns off runs to the end.
- Once the function has been called, the conditions are never checked again for that run, so a
  run that has begun is never skipped halfway through.

## The same work is done once

Two runs are **the same work** when they are for the same job with an equal input, as `JobData`
compares it, and for the same date. A job with no input has one kind of work. Two rules apply to
every job, with nothing to write:

1. **The same work is never queued twice.** A request for work that already has a run which has
   not begun joins that run, and nothing is added. A run has begun once its function has been
   called. The run keeps the higher priority and the later due time of the two.
2. **The same work never runs twice at once.** A run takes its *turn* when its function is first
   called, and keeps it until the run ends, through every attempt and every wait. Another run for
   the same work waits its turn.

Together they give what a request during a run should get: one more run, after the current one.
Requests with different inputs do not affect each other.

| Job | What happens |
| --- | --- |
| A refresh every 30 seconds, no input, whose run is slow | Runs never overlap or pile up. One run waits behind the slow one. |
| A dated daily job | Each date is its own work. Yesterday's run, still waiting, does not affect today's. |
| A daily job with no input, still waiting when the next day's occurrence arrives | Today's run waits until yesterday's ends. Make the job dated to treat days separately. |
| The same report requested twice by mistake | One run if the first has not begun; otherwise one more run after it. Use an idempotency key for an exact guarantee; see [the API](../integrate/api.md). |

**Rule 1 does not apply** to a deliberate run: a linked child, a backfill run, a retry by a person,
and a request made with `even_if_queued`, `dry_run`, `without_children`, `ignore_conditions`,
`not_before` or a timeout.

- A scheduled request that joins is not a run. The calendar shows its occurrence as skipped, naming
  the run it joined, for two days.
- The calendar finds an occurrence's run by its due time. A run that a later request joined has
  that request's due time, so the occurrence it was created for shows no run. When the later
  request is the schedule's next occurrence, the run shows there; when it is a person's or a
  program's start, such as Run now, it shows under no occurrence.

**Rule 2 has no exceptions.** Two policies widen it:

- `one_at_a_time` makes the whole job one turn.
- `one_per = field` makes each value of that field one turn.
- A run waiting its turn shows `queued_because = waiting_turn`. Waiting counts toward
  `give_up_after`.
- A run holds its turn while it waits, so a job that returns `not_ready` and takes turns holds back
  its other runs.
- Runs waiting their turn have no promised order.

The exact rules are in [section 5 of the specification](../engine/spec.md#5-the-same-work-rules).
