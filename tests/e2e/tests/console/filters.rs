//! The filters above the lists of tasks and runs and over the calendar's board: by kind of task, part of a
//! name, status and reason, each kept beside the others, and shown in the bar however it was set.

use crate::support;

use downbeat::rpc::types::RunStatus;
use downbeat_e2e::ScheduleGroup;
use jiff::civil::Time;

use super::calendar::{DAY, last_weekday, tally, texts};
use support::console::{Page, local_console_in};
use support::rpc::local_rpc_without_worker;
use support::schedules::seed_occurrence;
use support::{Console, Database, Ended, ended_yesterday, utc_at};

/// One task of each kind, by what starts it, together with a part of a name.
#[tokio::test]
async fn the_tasks_page_shows_only_the_kind_asked_for() {
    let database = Database::fresh().await;
    let (_app, console) = local_console_in(&database, ScheduleGroup::Firing).await;
    let all = console.page("/tasks").await;
    let next_of = |task: &str| {
        let row = format!("tr:has(#task-{task}) [data-test=next]");
        texts(&all, &row).pop().unwrap_or_else(|| panic!("a row of {task}"))
    };
    let mut kinds = 0;
    for (kind, task, others) in [
        ("periodic", "starts_by_midnight", "report"),
        ("set_times", "report", "shout"),
        ("after_task", "shout", "echo"),
        ("on_demand", "echo", "starts_by_midnight"),
    ] {
        let page = console.page(&format!("/tasks?kind={kind}")).await;
        let names = page.texts("task-name");
        assert!(names.contains(&task.to_owned()) && !names.contains(&others.to_owned()), "{kind}: {names:?}");
        assert_eq!(page.attribute("#filter-kind [selected]", "value").as_deref(), Some(kind));
        kinds += names.len();
    }
    assert_eq!(kinds, all.texts("task-name").len(), "each task is of one kind");
    assert!(next_of("starts_by_midnight").ends_with(" every 10m"), "{}", next_of("starts_by_midnight"));
    assert_eq!((next_of("shout"), next_of("echo")), ("after a task".to_owned(), "on demand".to_owned()));
    assert_eq!(next_of("switched_off"), "–", "its state says that it is off");

    let both = console.page("/tasks?find=weekdays&kind=set_times").await;
    assert_eq!(both.texts("task-name"), ["dated"], "found by the rule for its dates, and of the kind");
    assert_eq!(both.attribute("#find", "value").as_deref(), Some("weekdays"), "each filter keeps the other");
    assert!(console.page("/tasks?find=weekdays&kind=on_demand").await.texts("task-name").is_empty());
    assert!(console.page("/tasks?find=quick").await.texts("task-name").contains(&"on_its_own_queue".to_owned()));
    assert_eq!(console.page("/tasks?find=&kind=").await.texts("task-name"), all.texts("task-name"), "none is set");
    assert_eq!(console.get("/tasks?kind=hourly").await.status, 400);
}

/// By part of a name, by kind, by status and by reason. A rarer filter shows in the bar while it is set, as a
/// link from another page sets it too.
#[tokio::test]
async fn the_runs_page_narrows_by_name_kind_status_and_reason() {
    let database = Database::fresh().await;
    for ended in [
        Ended::new("echo", "succeeded"),
        Ended { warned: true, ..Ended::new("shout", "succeeded") },
        Ended::new("report", "failed"),
        Ended::new("gone_since", "failed"),
    ] {
        ended_yesterday(&database.pool, ended).await;
    }
    sqlx::query("UPDATE downbeat.run SET failed_because = 'timeout' WHERE task_name = 'report'")
        .execute(&database.pool)
        .await
        .unwrap();
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let shown = async |query: &str| {
        let mut tasks = console.page(&format!("/runs?{query}")).await.texts("run-task");
        tasks.sort_unstable();
        tasks.join(" ")
    };

    for (query, tasks) in [
        ("", "echo gone_since report shout"),
        ("find=&kind=&status=", "echo gone_since report shout"),
        ("find=ECH", "echo"),
        ("find=basics", "echo shout"),
        ("find=nothing-like-this", ""),
        ("kind=after_task", "shout"),
        ("kind=on_demand", "echo"),
        ("kind=on_demand&find=shout", ""),
        ("pipeline=basics", "echo shout"),
        ("pipeline=basics&task=echo", "echo"),
        ("task=gone_since", "gone_since"),
        ("status=needs_attention", "gone_since report shout"),
        ("status=needs_attention&kind=set_times", "report"),
        ("why=failed_because:timeout", "report"),
        ("status=needs_attention&why=failed_because:timeout", "report"),
        ("status=succeeded&why=failed_because:timeout", "echo shout"),
    ] {
        assert_eq!(shown(query).await, tasks, "{query}");
    }
    assert_eq!(console.get("/runs?kind=hourly").await.status, 400);

    let plain = console.page("/runs").await;
    let reason = |page: &Page, row: &str| texts(page, &format!("tr:has(a[href$={row}]) .rest"));
    assert_eq!(reason(&plain, "shout"), ["With a warning: rows skipped. · 1 warning"]);
    let waiting = |page: &Page| texts(page, ".more .field > span").join(", ");
    let rarer = "Reason, Started by, Pipeline, Queue, Input, From, To";
    assert_eq!(waiting(&plain), rarer);
    assert!(plain.text("clear").is_none(), "nothing to clear");
    let of_task = console.page("/runs?task=gone_since").await;
    assert_eq!(waiting(&of_task), format!("{rarer}, For date"), "a date means one only of a task");
    assert_eq!(of_task.attribute("#filter-task [selected]", "value").as_deref(), Some("gone_since"));
    assert_eq!(of_task.attribute("[data-test=clear]", "href").as_deref(), Some("/runs"));

    // Only reasons of the status, which a reason brings with it.
    let offered = |page: &Page| texts(page, "#filter-why option").len();
    let by_reason = console.page("/runs?why=failed_because:timeout").await;
    assert_eq!(by_reason.attribute("#filter-status [selected]", "value").as_deref(), Some("failed"));
    assert!(!waiting(&by_reason).contains("Reason"), "it stands in the bar");
    let dropped_by = by_reason.attribute("#filter-why", "data-of");
    assert_eq!(dropped_by.as_deref(), Some("status"), "another status drops it");
    assert!(offered(&plain) > offered(&by_reason) && offered(&by_reason) > 1);
    assert!(!waiting(&console.page("/runs?status=cancelled").await).contains("Reason"), "a cancelled run has one");
}

/// The schedules of one kind alone, with what else is asked for, and from day to day. The header's counts
/// stay those of the whole day.
#[tokio::test]
async fn the_calendar_shows_only_the_kind_asked_for() {
    let database = Database::fresh().await;
    let (_app, console) = local_console_in(&database, ScheduleGroup::Firing).await;
    let every = "on_the_clock_every_ten_minutes".to_owned();
    let whole = console.page(DAY).await;
    let periodic = console.page(&format!("{DAY}&kind=periodic")).await;
    let set_times = console.page(&format!("{DAY}&kind=set_times")).await;
    assert!(periodic.texts("schedule").contains(&every), "{:?}", periodic.texts("schedule"));
    assert!(!set_times.texts("schedule").contains(&every) && !set_times.texts("schedule").is_empty());
    let rows = |page: &Page| page.texts("schedule").len() + page.texts("day-off").len();
    assert_eq!(rows(&periodic) + rows(&set_times), rows(&whole), "each is of one kind");
    assert_eq!(tally(&periodic), tally(&whole));

    let next = periodic.attribute("[data-test=next-day]", "href");
    assert_eq!(next.as_deref(), Some("/calendar?date=2030-01-08&kind=periodic"));
    let both = console.page(&format!("{DAY}&kind=set_times&find=every_ten")).await;
    assert_eq!(both.text("entries").as_deref(), Some("No schedule matches."));
    assert_eq!(both.attribute("[data-test=clear]", "href").as_deref(), Some(DAY));
}

/// A time that passed and left neither a run nor a reason is counted and found; one to come is not.
#[tokio::test]
async fn a_time_that_left_no_record_is_found() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let date = last_weekday();
    let at = utc_at(date, Time::new(6, 0, 0, 0).unwrap());
    seed_occurrence(&database.pool, "dated", "dated", at, RunStatus::Succeeded).await;

    let missing = console.page(&format!("/calendar?date={date}&show=no_record")).await;
    let found = missing.texts("schedule");
    assert!(found.contains(&"report".to_owned()) && !found.contains(&"dated".to_owned()), "{found:?}");
    assert_eq!(tally(&missing)[1], format!("{} had times with no run", found.len()));
    assert!(
        missing.texts("counts").iter().all(|counts| counts.contains("had no run")),
        "{:?}",
        missing.texts("counts")
    );
    let ahead = console.page(&format!("{DAY}&show=no_record")).await;
    assert_eq!(ahead.text("entries").as_deref(), Some("No schedule matches."));
    assert!(tally(&ahead).iter().all(|count| !count.contains("no run")), "{:?}", tally(&ahead));
}
