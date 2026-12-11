# Screens

For people who use the console. It lists what each screen shows and which actions it offers.
Each action is described in [Actions](actions.md); turning the console on is in
[Console setup](../run/console.md).

## Everywhere

- The top bar links the sections: Overview, Tasks, Runs, Pipelines, Queues, Calendar, Report and
  Audit. It names who is signed in, with **Sign out**, or says "local mode".
- Every time is shown in the definition's zone, and each page names that zone.
- Filters, searches and pages live in the address, so a reload, the Back button or a shared link
  keeps them.
- While a page shows queued or running work, its live parts read themselves again every five
  seconds, so a run's status, a task's runs and the Overview move on by themselves. It stops when
  nothing shown is unfinished. Reload the page to read everything at once.
- Every action asks you to confirm first, most with a preview; see
  [How every action works](actions.md#how-every-action-works).

## The screens

| Screen | Shows | Actions |
| --- | --- | --- |
| Overview | What needs attention now: how much is running, queued and needing attention, tasks whose last run needs attention (it failed, expired without `.expire_quietly()`, or succeeded with warnings no one marked; never a dry run), schedules that cannot fire, overdue tasks, what is running (slow runs marked), and what is paused. Each count links to what it counts. | |
| Tasks | Every task: its last and next run, pipeline, queue, and whether it is off in this deployment, paused or overdue. The next run is the first occurrence its schedules would run, after their [rules](../build/schedules.md#deciding-each-occurrence), its dates and dated overrides, within 400 days. **Find** keeps the tasks whose name, pipeline or description holds the text. | |
| Task | One task: its queue and dates, and its last run with its reason. Whether it is off in this deployment, paused or overdue. Its recent runs and its backfills. Its schedules, each with its next run and the input it gives a run now; "None soon" when none runs within the Tasks screen's window. What starts it, its limits (first, the longest a run can work, retries included), and its input and output. | Start…, Backfill… (a task that does not run for its newest date only), Pause… or Resume. Beside each schedule: Run now…, and Pause… or Resume. A task that is off offers no Start, Backfill or Run now. |
| Runs | Runs, unfinished first, then finished, newest first, a page at a time. Filter by status, task and pipeline; **More filters** holds why, started by, queue, an input field, a time window and the date a run is for, and opens when one of them is set. | |
| Run | One run. Its status, reason and progress come first. Then its facts, warnings and error, and the end of a program's standard error. Then its input and output, its last calls, and the runs before and after it in the chain (its parents and children). | Cancel…, Check now…, Retry this step…, Restart from here…, Mark succeeded…, each when it applies. |
| Chain | One chain task by task, with each run's status and reason, or why a task has no run, such as "Left out: this chain is a dry run, and … does not take `DryRun`." for a task a dry run left out, and every task below it. Its **After** column names the parents of the link through which the chain reaches the task. | Retry this step… beside a task's newest failed run, Cancel the chain… |
| Pipelines | Every pipeline with its tasks and how its latest chains went. | |
| Pipeline | One pipeline's tasks and links as a table, each task's status in its newest chain, and its recent chains. A task that can follow more than one set of tasks (several links) shows each, with the name of the rule that decides whether the link is taken (`.when`). | |
| Queues | For each queue: how many runs are queued and running, why they wait, the longest wait, the workers serving it with their slots and build, and its pause. | Pause… or Resume a queue; Pause everything… or Resume everything. |
| Calendar | Every occurrence of every schedule on a date, in time order, with days off, dated overrides and pauses, and the run each past occurrence had. A schedule a [replacement schedule](../build/schedules.md#a-replacement-schedule) replaces that day is off, with a reason that names the replacement, such as `2026-11-09 is one of late_close_days: daily_report_on_late_close_days runs instead`. An occurrence that made no run shows as skipped, with why: it joined a run already queued, a later occurrence took its still-queued run over (the reason names that schedule and due time, and the run shows under it), or its work was already done. A schedule that fires more than once that day is one row that counts what its occurrences became; **Show each** lists them one by one. | Turn this date off for some schedules, and Remove… an override. |
| Report | How each task did over the last 7, 14 or 30 days: runs and failures per day, failure rate and times, then yesterday's failed runs, its expired runs that need attention, and the runs that succeeded with warnings. A day's cell names its failed runs in red, or else its expired runs that need attention, or else its warned runs, in amber. By default it lists only the tasks that ran; **Show every task** lists all. | |
| Audit | Who did what to tasks on this server, newest first. | |

## Reading a run's page

- The status and the reason come first; read the reason before anything else
  ([Reading runs](runs.md)).
- **Started by** names the schedule, the person or program, the schedule a person ran now, or the
  backfill.
- A run with a log link shows it; the link comes from the definition's `log_link`.
- The calls list shows each call's worker, build and how it ended, so a run that moved between
  workers during a deploy is easy to follow.
