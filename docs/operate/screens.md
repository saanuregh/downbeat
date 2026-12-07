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
| Overview | What needs attention now: how much is running, queued and failing, tasks whose last run failed, schedules that cannot fire, overdue tasks, what is running (slow runs marked), and what is paused. Each count links to what it counts. | |
| Tasks | Every task: its last and next run, pipeline, queue, and whether it is paused or overdue. The next run is the first occurrence its schedules' [rules](../build/schedules.md#deciding-each-occurrence) and dates would run, after dated overrides, within 400 days. **Find** keeps the tasks whose name, pipeline or description holds the text. | |
| Task | One task: its kind, queue and dates, its last run and its reason, whether it is paused or overdue, its recent runs, its backfills, its schedules with each one's next run ("None soon" when none runs within 400 days) and the input each gives a run now, what starts it, its limits, and its input and output. | Start…, Backfill… (a dated task that is not `latest_date_only`), Pause… or Resume; beside each schedule Run now… and Pause… or Resume. |
| Runs | Runs, unfinished first, then finished, newest first, a page at a time. Filter by status, task and pipeline; **More filters** holds why, started by, queue, an input field, a time window and the date a run is for, and opens when one of them is set. | |
| Run | One run: its status, reason and progress first, then its facts, warnings, error, the end of a program's standard error, input and output, its last calls, and its parents and children. | Cancel…, Check now…, Retry this step…, Restart from here…, Mark succeeded…, each when it applies. |
| Chain | One chain task by task, with each run's status and reason, or why a task has no run. Its **After** column names the parents of the link through which the chain reaches the task. | Retry this step… beside a task's newest failed run, Cancel the chain… |
| Pipelines | Every pipeline with its tasks and how its latest chains went. | |
| Pipeline | One pipeline's tasks and links as a table, each task's status in its newest chain, and its recent chains. A task with several links shows each, with its `.when` rule. | |
| Queues | For each queue: how many runs are queued and running, why they wait, the longest wait, the workers serving it with their slots and build, and its pause. | Pause… or Resume a queue; Pause everything… or Resume everything. |
| Calendar | Every occurrence of every schedule on a date, in time order, with days off, dated overrides and pauses, and the run each past occurrence had. A schedule that fires more than once that day is one row that counts what its occurrences became; **Show each** lists them one by one. | Turn this date off for some schedules, and Remove… an override. |
| Report | How each task did over the last 7, 14 or 30 days: runs and failures per day, failure rate and times, then yesterday's failed runs and the runs that succeeded with warnings. By default it lists only the tasks that ran; **Show every task** lists all. | |
| Audit | Who did what to tasks on this server, newest first. | |

## Reading a run's page

- The status and the reason come first; read the reason before anything else
  ([Reading runs](runs.md)).
- **Started by** names the schedule, the person or program, the schedule a person ran now, or the
  backfill.
- A run with a log link shows it; the link comes from the definition's `log_link`.
- The calls list shows each call's worker, build and how it ended, so a run that moved between
  workers during a deploy is easy to follow.
