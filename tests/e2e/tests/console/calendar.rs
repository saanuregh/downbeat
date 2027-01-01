//! The console's calendar, read and used as a person does in `DOWNBEAT_LOCAL` mode: the board of a day's
//! schedules under their pipelines with the tasks that start after them, one schedule's occurrences,
//! and turning a date off for the ticked schedules and back on.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{PageRequest, RunStatus};
use downbeat_e2e::ScheduleGroup;
use jiff::civil::{Date, Time, Weekday};
use jiff::{Timestamp, ToSpan};
use scraper::Selector;
use support::console::{Page, local_console_in};
use support::rpc::{fresh_local_rpc, local_rpc_with, local_rpc_without_worker};
use support::schedules::{seed_follow_on, seed_occurrence, turn_off};
use support::{Console, Database, SOON, eventually, fresh_local_console, snapshot, utc_at, utc_date, utc_today};

pub(super) const DAY: &str = "/calendar?date=2030-01-07";

/// The text of every element `selector` (CSS) matches, its runs of spaces as one.
pub(super) fn texts(page: &Page, selector: &str) -> Vec<String> {
    let selector = Selector::parse(selector).unwrap();
    let text = |element: scraper::ElementRef<'_>| element.text().collect::<String>();
    page.html.select(&selector).map(|element| text(element).split_whitespace().collect::<Vec<_>>().join(" ")).collect()
}

/// What the day's header counts: its schedules, then those that failed, had times with no run, and are off.
pub(super) fn tally(page: &Page) -> Vec<String> {
    texts(page, "[data-test=tally] > span")
}

/// How many of its schedules failed, as the day's header says it.
pub(super) fn failed_count(page: &Page) -> Option<String> {
    tally(page).into_iter().find(|count| count.ends_with(" failed"))
}

/// The schedules whose rows have a tick box.
fn offered(page: &Page) -> Vec<String> {
    let boxes = Selector::parse("td.tick input[name=schedule]").unwrap();
    page.html.select(&boxes).filter_map(|field| field.value().attr("value").map(str::to_owned)).collect()
}

/// The newest audit row's actor and action.
async fn last_audit(database: &Database) -> (String, String) {
    sqlx::query_as("SELECT actor, action FROM downbeat.audit ORDER BY audit_id DESC LIMIT 1")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

/// The latest weekday before today, whose occurrences are all past.
pub(super) fn last_weekday() -> Date {
    let yesterday = utc_date(Timestamp::now()).yesterday().unwrap();
    std::iter::successors(Some(yesterday), |day| day.yesterday().ok())
        .find(|day| !matches!(day.weekday(), Weekday::Saturday | Weekday::Sunday))
        .unwrap()
}

#[tokio::test]
async fn the_calendar_groups_schedules_by_pipeline_and_finds_what_leads_to_a_task() {
    let (_database, _app, console) = fresh_local_console().await;

    let day = console.page(DAY).await;
    assert_eq!(day.text("heading").as_deref(), Some("Monday 7 January 2030"));
    let clock = "[data-test=pipeline]:has([data-test=schedule][title=report])";
    assert_eq!(texts(&day, &format!("{clock} [data-test=schedule]")), ["report", "dated"], "as the pipeline has them");
    let each = day.attribute("[data-test=show-each][href$=\"schedule=report\"]", "href");
    assert_eq!(each.as_deref(), Some("/calendar?date=2030-01-07&schedule=report"));
    assert_eq!(texts(&day, "[data-test=show-each][href$=\"schedule=report\"]"), ["09:00, 17:00"]);
    let searched = console.page(&format!("{DAY}&find=report")).await;
    let each = searched.attribute("[data-test=show-each]", "href");
    assert_eq!(each, Some(format!("{DAY}&find=report&schedule=report")), "the way back keeps the search");
    assert!(offered(&day).is_empty(), "no boxes until they are asked for");
    let pick = day.attribute("[data-test=pick]", "href").expect("a way to turn some off");
    assert_eq!(pick, format!("{DAY}&pick=1"));
    let day = console.page(&pick).await;
    assert!(!offered(&day).is_empty() && day.text("pick").is_none());
    let next = day.attribute("[data-test=next-day]", "href");
    assert_eq!(next.as_deref(), Some("/calendar?date=2030-01-08&pick=1"), "the boxes stay from day to day");
    assert_eq!(day.attribute("[data-test=stop-picking]", "href").as_deref(), Some(DAY));
    let off = day.texts("day-off");
    assert!(off.iter().any(|off| off.starts_with("switched_off_daily")), "one a rule turns off is folded: {off:?}");
    assert!(!offered(&day).contains(&"switched_off_daily".to_owned()), "and cannot be turned off again");

    let found = console.page(&format!("{DAY}&find=Notes_dated")).await;
    assert_eq!(found.texts("schedule"), ["dated"], "the schedule whose task it follows");
    assert_eq!(texts(&found, "[data-test=follow-on] a"), ["notes_dated"]);
    assert!(found.attribute("details.starts", "open").is_some(), "with the task it was found by in view");
    assert_eq!(texts(&found, "[data-test=starts]"), ["starts 1"]);
    let next = found.attribute("[data-test=next-day]", "href");
    assert_eq!(next.as_deref(), Some("/calendar?date=2030-01-08&find=Notes_dated"), "the next day keeps the search");
    let nothing = console.page(&format!("{DAY}&find=no_such_task")).await;
    assert_eq!(nothing.text("entries").as_deref(), Some("No schedule matches."));

    let by_rule = console.page(&format!("{DAY}&find=weekday")).await;
    assert_eq!(by_rule.texts("schedule"), ["dated"], "a rule for its dates");

    let off = console.page(&format!("{DAY}&show=off")).await;
    assert!(off.texts("schedule").is_empty() && !off.texts("day-off").is_empty(), "only what is off");
    let folded = console.page(&format!("{DAY}&fold=1")).await;
    assert!(folded.attribute("[data-test=pipeline] > details:not(.none)", "open").is_none(), "a line a pipeline");
    assert_eq!(folded.attribute("[data-test=fold]", "href").as_deref(), Some(DAY), "and the way to open them all");

    let task = console.page("/tasks/dated").await;
    let link = task.attribute("[data-test=on-the-calendar]", "href").expect("a task leads to its day");
    assert_eq!(console.page(&link).await.attribute("#date", "value"), Some(utc_today().to_string()));
    assert!(console.page("/tasks/notes_dated").await.attribute("[data-test=on-the-calendar]", "href").is_some());
    let by_hand = console.page("/tasks/echo").await;
    assert!(by_hand.attribute("[data-test=on-the-calendar]", "href").is_none(), "no schedule leads to it");
}

#[tokio::test]
async fn the_calendar_reads_its_day_from_the_address() {
    let (_database, _app, console) = fresh_local_console().await;
    let unread = console.get("/calendar?date=not-a-date").await;
    assert_eq!((unread.status, unread.text("error").as_deref()), (400, Some("`not-a-date` is not a date")));
    for unknown in ["show=nothing", "kind=nothing"] {
        assert_eq!(console.get(&format!("{DAY}&{unknown}")).await.status, 400, "{unknown}");
    }
    let unset = console.page(&format!("{DAY}&find=&kind=&show=&schedule=")).await;
    assert_eq!(unset.texts("schedule"), console.page(DAY).await.texts("schedule"), "as a form without a script asks");
    let cleared = console.page("/calendar?date=").await;
    assert_eq!(cleared.attribute("#date", "value"), Some(utc_today().to_string()), "an emptied date shows today");
    assert!(cleared.text("read-at").unwrap().starts_with("At "), "today's page says when it was read");
    assert!(cleared.text("today").is_none(), "it is today");
    assert_eq!(console.page(DAY).await.attribute("[data-test=today]", "href").as_deref(), Some("/calendar"));
}

/// A failed task that starts after a schedule's counts for the schedule, its pipeline and the day, and
/// shows among those that failed; so does a run that has not finished show as what it is.
#[tokio::test]
async fn a_failed_follow_on_task_counts_for_its_schedule() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let date = last_weekday();
    let at = |hour: i8| utc_at(date, Time::new(hour, 0, 0, 0).unwrap());
    let ran = seed_occurrence(&database.pool, "dated", "dated", at(6), RunStatus::Succeeded).await;
    let failed = seed_follow_on(&database.pool, ran, "notes_dated", RunStatus::Failed).await;
    seed_occurrence(&database.pool, "report", "report", at(9), RunStatus::Queued).await;

    let day = console.page(&format!("/calendar?date={date}")).await;
    assert_eq!(failed_count(&day).as_deref(), Some("1 failed"));
    let clock = "[data-test=pipeline]:has([data-test=schedule][title=dated])";
    assert_eq!(texts(&day, &format!("{clock} [data-test=pipeline-now]")), ["1 failed 1 queued"]);
    assert!(texts(&day, "[data-test=pipeline-now]").iter().all(|now| now != "all done"), "work is still queued");
    let row = |schedule: &str| format!("tr:has([data-test=schedule][title={schedule}]) [data-test=counts]");
    let alone = day.attribute("details.single [data-test=schedule]", "title").expect("a pipeline of one schedule");
    turn_off(&database.pool, &alone, &[date]).await;
    let off = console.page(&format!("/calendar?date={date}")).await;
    let hides_its_line = off.attribute(&format!("details.single:has([title={alone}])"), "class").is_some();
    assert!(!hides_its_line, "turned off, its row has no room for what its runs became");
    assert_eq!(texts(&day, &row("report")), ["queued ".to_owned() + &queued_at(&day) + " 1 had no run"]);

    let failures = console.page(&format!("/calendar?date={date}&show=failed")).await;
    assert_eq!(failures.texts("schedule"), ["dated"]);
    assert_eq!(texts(&failures, &row("dated")), ["succeeded 06:01"], "it did well itself");
    assert_eq!(texts(&failures, "[data-test=starts]"), ["starts 1 · 1 failed"]);
    assert!(failures.attribute("details.starts", "open").is_some(), "the failure is in view");
    let run = failures.attribute("[data-test=follow-on] td.now a", "href");
    assert_eq!(run, Some(format!("/runs/{failed}")));

    let expired = "UPDATE downbeat.run SET status = 'expired', failed_because = NULL WHERE run_id = $1";
    support::sql(&database, expired, failed).await;
    let day = console.page(&format!("/calendar?date={date}")).await;
    assert!(texts(&day, "[data-test=starts]").contains(&"starts 1 · 1 expired".to_owned()), "what became of it");
}

/// Only a day on which everything went well is all done: a run that expired is no success, nor is one of
/// several occurrences known to be when only what followed the latest is read.
#[tokio::test]
async fn a_pipeline_is_all_done_only_when_everything_went_well() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let console = Console::new(&rpc.base);
    let date = last_weekday();
    let at = |hour: i8| utc_at(date, Time::new(hour, 0, 0, 0).unwrap());
    let ran = seed_occurrence(&database.pool, "dated", "dated", at(6), RunStatus::Succeeded).await;
    seed_follow_on(&database.pool, ran, "notes_dated", RunStatus::Succeeded).await;
    let missed = seed_occurrence(&database.pool, "report", "report", at(9), RunStatus::Expired).await;
    seed_occurrence(&database.pool, "report", "report", at(17), RunStatus::Succeeded).await;
    let now = "[data-test=pipeline]:has([data-test=schedule][title=report]) [data-test=pipeline-now]";

    let day = console.page(&format!("/calendar?date={date}")).await;
    assert_eq!(texts(&day, now), ["1 expired"]);
    assert_eq!(failed_count(&day), None, "it did not start, so it did not fail");
    assert!(tally(&day)[0].ends_with(" schedules"), "how many there are is always said: {:?}", tally(&day));

    sqlx::query("UPDATE downbeat.run SET status = 'succeeded' WHERE run_id = $1")
        .bind(missed)
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(texts(&console.page(&format!("/calendar?date={date}")).await, now), ["all done"]);
}

/// The time the one queued run on the page shows, which is when it was made.
fn queued_at(page: &Page) -> String {
    texts(page, ".badge.wait + [data-test=run]").pop().expect("a queued run")
}

#[tokio::test]
async fn one_schedules_occurrences_page_by_cursor_and_keep_their_day() {
    let database = Database::fresh().await;
    let (_app, console) = local_console_in(&database, ScheduleGroup::Firing).await;
    let every = "on_the_clock_every_ten_minutes";

    let first = console.page(&format!("{DAY}&schedule={every}")).await;
    assert_eq!(first.texts("schedule").len(), 50, "a page holds fifty occurrences");
    let next = first.attribute("[data-test=pager-next]", "href").expect("144 occurrences need three pages");
    assert!(next.contains(&format!("schedule={every}")) && next.contains("&cursor="), "{next}");
    let second = console.page(&next).await;
    assert_eq!(second.texts("schedule").len(), 50);
    assert_eq!(second.attribute("#filter-schedule [selected]", "value").as_deref(), Some(every));
    assert_eq!(second.attribute("[data-test=pager-first]", "href"), Some(format!("{DAY}&schedule={every}")));
    assert_eq!(second.attribute("[data-test=clear]", "href").as_deref(), Some(DAY));
    let next_day = second.attribute("[data-test=next-day]", "href");
    assert_eq!(next_day, Some(format!("/calendar?date=2030-01-08&schedule={every}")), "the schedule's next day");
    // Without a date the page shows today, and its pager keeps that date, so a page opened before
    // midnight still continues the same day after it.
    let today = console.page(&format!("/calendar?schedule={every}")).await;
    let next = today.attribute("[data-test=pager-next]", "href").expect("144 occurrences need three pages");
    assert!(next.contains(&format!("date={}", utc_today())) && next.contains("&cursor="), "{next}");

    // Every schedule fits on one page of the board, with more of them turned off than a list's page holds.
    let crowd: Vec<String> = (0..51).map(|index| format!("never_on_the_clock_crowd_{index:02}")).collect();
    for schedule in &crowd {
        turn_off(&database.pool, schedule, &["2030-01-07".parse().unwrap()]).await;
    }
    let day = console.page(DAY).await;
    assert_eq!(day.texts("turned-off").len(), 51);
    assert!(day.text("pager").is_none());
}

/// The list of overrides starts 30 days back; a day's board shows its own however old they are.
#[tokio::test]
async fn a_day_long_ago_shows_who_turned_it_off() {
    let database = Database::fresh().await;
    let long_ago = utc_today().saturating_sub(60.days());
    // A server prunes an override this old once at its start, then not for an hour.
    turn_off(&database.pool, "report", &[long_ago]).await;
    let rpc = local_rpc_without_worker(&database).await;
    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.schedule_override)", SOON).await;
    turn_off(&database.pool, "report", &[long_ago]).await;
    let console = Console::new(&rpc.base);

    let day = console.page(&format!("/calendar?date={long_ago}")).await;
    let row = "tr:has([data-test=schedule][title=report])";
    assert_eq!(texts(&day, &format!("{row} [data-test=turned-off]")), ["test: test"]);
    assert_eq!(texts(&day, &format!("{row} [data-test=remove-override]")), ["Turn back on…"]);
    let picking = console.page(&format!("/calendar?date={long_ago}&pick=1")).await;
    assert!(!offered(&picking).contains(&"report".to_owned()), "it is off already");
    let alone = console.page(&format!("/calendar?date={long_ago}&schedule=report")).await;
    assert_eq!(alone.text("turned-off").as_deref(), Some("turned off By test: test"));
}

/// Past the 200 schedules a page holds, its links go on from where it is, but for those to another day.
#[tokio::test]
async fn a_board_of_more_schedules_than_a_page_holds_goes_on_to_the_next() {
    let database = Database::fresh().await;
    let many = [("E2E_MEASURED_SCHEDULES", "210")];
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Measured, &many).await;
    let console = Console::new(&rpc.base);
    let rows = |page: &Page| page.texts("schedule").len() + page.texts("day-off").len();

    let first = console.page(DAY).await;
    assert_eq!(rows(&first), 200);
    let next = first.attribute("[data-test=pager-next]", "href").expect("more than a page of schedules");
    let second = console.page(&next).await;
    assert!(rows(&second) >= 10 && second.text("pager-next").is_none(), "the rest: {}", rows(&second));
    let on_first = first.texts("schedule");
    assert!(second.texts("schedule").iter().all(|schedule| !on_first.contains(schedule)), "each on one page");

    let fold = second.attribute("[data-test=fold]", "href").unwrap();
    assert!(fold.contains("&cursor="), "folding stays on this page: {fold}");
    let elsewhere = console.page(&format!("{DAY}&find=no_such_task")).await;
    assert_eq!(elsewhere.text("entries").as_deref(), Some("No schedule on this page matches."));
    let folded = console.page(&fold).await;
    assert_eq!(folded.texts("schedule"), second.texts("schedule"));
    let first_again = second.attribute("[data-test=pager-first]", "href");
    assert_eq!(first_again.as_deref(), Some(DAY));
    let next_day = second.attribute("[data-test=next-day]", "href");
    assert_eq!(next_day.as_deref(), Some("/calendar?date=2030-01-08"), "another day starts at its first page");

    // Turned off, each still says so, also past as many as a list of overrides answers.
    for index in 0..210 {
        let schedule = format!("on_many_schedules_every_minute_{index}");
        turn_off(&database.pool, &schedule, &["2030-01-08".parse().unwrap()]).await;
    }
    let first = console.page(&next_day.unwrap()).await;
    let second = console.page(&first.attribute("[data-test=pager-next]", "href").unwrap()).await;
    assert_eq!(first.texts("turned-off").len() + second.texts("turned-off").len(), 210);
}

#[tokio::test]
async fn schedules_are_turned_off_and_back_on_from_the_board() {
    let (database, _app, console) = fresh_local_console().await;
    let fields = [("date", "2030-01-07"), ("find", "ed"), ("schedule", "report"), ("schedule", "dated")];

    let before = snapshot(&database).await;
    let preview = console.preview("/calendar/overrides", &fields).await;
    assert_eq!(preview.text("heading").as_deref(), Some("Turn 2 schedules off on 2030-01-07?"));
    let effects = texts(&preview, "[data-test=effects] li");
    let expected =
        ["report will not run on 2030-01-07, 2 times.", "dated will not run on 2030-01-07. 1 task starts after it."];
    assert_eq!(effects, expected);
    assert!(preview.attribute("#note", "required").is_some(), "the preview asks why");
    assert_eq!(snapshot(&database).await, before, "a preview writes nothing");

    let fields = [&fields[..], &[("pick", "1"), ("note", "exchange holiday")]].concat();
    let day = console.act("/calendar/overrides", &fields).await;
    assert!(day.text("pick").is_some(), "once it is done the boxes go");
    assert_eq!(day.attribute("[data-test=find]", "value").as_deref(), Some("ed"), "back to the same view");
    let day_whole = console.page(DAY).await;
    let alone = console.page(&format!("{DAY}&schedule=report")).await;
    let why = "turned off By local@localhost: exchange holiday";
    assert_eq!(alone.text("turned-off").as_deref(), Some(why), "its own list says why it is empty");
    assert_eq!(day_whole.texts("turned-off"), ["local: exchange holiday", "local: exchange holiday"]);
    let offered = offered(&console.page(&format!("{DAY}&pick=1")).await);
    assert!(
        !offered.is_empty() && !offered.contains(&"report".to_owned()) && !offered.contains(&"dated".to_owned()),
        "{offered:?}"
    );
    let person = "local@localhost".to_owned();
    assert_eq!(last_audit(&database).await, (person.clone(), "add_override".to_owned()));

    let button = "tr:has([data-test=schedule][title=report]) [data-test=remove-override]";
    let remove = day_whole.attribute(button, "formaction").expect("the row has the way back");
    let ticked = [("date", "2030-01-07"), ("schedule", "weekly"), ("note", "typed before")];
    let confirm = console.preview(&remove, &ticked).await;
    assert_eq!(confirm.text("heading").as_deref(), Some("Turn report back on?"));
    let turned_off = "local@localhost turned it off: exchange holiday";
    assert_eq!(confirm.text("facts").as_deref(), Some(turned_off), "in full, which the row may cut short");
    let effect = "report runs at its usual times still to come on 2030-01-07 again.";
    assert_eq!(confirm.text("effects").as_deref(), Some(effect));
    let undated = console.preview(&remove, &[]).await;
    assert_eq!(undated.text("effects").as_deref(), Some(effect), "the date it is off on, not today");
    let kept = console.back(&confirm).await;
    assert_eq!(kept.attribute("#turn-off [name=schedule]", "value").as_deref(), Some("weekly"), "Back keeps the ticks");
    assert_eq!(kept.attribute("#turn-off [name=note]", "value").as_deref(), Some("typed before"));
    let day = console.act(&remove, &[("date", "2030-01-07")]).await;
    assert_eq!(day.texts("turned-off").len(), 1, "the other stays off");
    assert_eq!(last_audit(&database).await, (person, "remove_override".to_owned()));
    // A time that passed while it was off may be caught up on, which the page says of today and before.
    turn_off(&database.pool, "report", &[utc_today()]).await;
    let today = console.page("/calendar").await;
    let caught_up = today.attribute(button, "formaction").expect("today's row has the way back");
    let confirm = console.preview(&caught_up, &[]).await;
    let effect = format!(
        "report runs at its usual times still to come on {} again. If a time passed while it was off, the latest of \
         them may start now.",
        utc_today()
    );
    assert_eq!(confirm.text("effects"), Some(effect));
    let yesterday = utc_today().yesterday().unwrap();
    turn_off(&database.pool, "report", &[yesterday]).await;
    let past = console.page(&format!("/calendar?date={yesterday}")).await;
    let confirm = console.preview(&past.attribute(button, "formaction").unwrap(), &[]).await;
    assert!(confirm.text("effects").unwrap().starts_with(&format!("report is no longer off on {yesterday}. If")));
    let again = console.preview(&remove, &[("date", "2030-01-07"), ("confirm", "yes")]).await;
    assert_eq!(again.status, 404);
    assert!(again.text("refused").is_some() && !again.texts("schedule").is_empty(), "a second confirm shows the day");
}

#[tokio::test]
async fn a_refused_turn_off_keeps_what_was_ticked() {
    let (database, rpc) = fresh_local_rpc().await;
    let console = Console::new(&rpc.base);
    let before = snapshot(&database).await;

    let none = console.preview("/calendar/overrides", &[("date", "2030-01-07"), ("note", "holiday")]).await;
    assert_eq!(none.status, 400);
    assert_eq!(none.text("refused").as_deref(), Some("Name at least one schedule"));
    assert!(!offered(&none).is_empty(), "to choose from");
    let posted = [("date", "2030-01-07"), ("schedule", "report"), ("note", " "), ("confirm", "yes")];
    let no_note = console.preview("/calendar/overrides", &posted).await;
    assert_eq!(no_note.text("refused").as_deref(), Some("An override needs a note saying why"));
    assert!(no_note.attribute("[name=schedule][value=report]", "checked").is_some(), "still ticked");
    assert_eq!(snapshot(&database).await, before, "a refusal writes nothing");

    // The day cannot be read from a cursor that is none, which stands for any failure to read it: what was
    // ticked and written stays, and the page does not say the day has no schedules.
    let posted = [
        ("date", "2030-01-07"),
        ("cursor", "none"),
        ("schedule", "report"),
        ("schedule", "no_such_schedule"),
        ("note", "exchange holiday"),
        ("confirm", "yes"),
    ];
    let unread = console.preview("/calendar/overrides", &posted).await;
    assert_eq!(unread.text("refused").as_deref(), Some("There is no schedule named no_such_schedule"));
    assert_eq!(unread.text("entries").as_deref(), Some("The schedules could not be read. Try again."));
    let ticked = texts(&unread, "#turn-off label.choice:has(input[checked])");
    assert_eq!(ticked, ["report", "no_such_schedule"], "still ticked, with no rows to tick");
    assert_eq!(unread.attribute("#turn-off [name=note]", "value").as_deref(), Some("exchange holiday"));
    assert_eq!(snapshot(&database).await, before, "a refusal writes nothing");

    // From a later page of the board, the same page again; a tick it has no row for has a box of its own.
    let first_only =
        methods::CalendarSchedules { date: Some("2030-01-07".parse().unwrap()), page: PageRequest::new().limit(1) };
    let first = rpc.call(first_only).await;
    let cursor = first.next_cursor.expect("more schedules than one");
    let later = console.page(&format!("{DAY}&pick=1&cursor={cursor}")).await;
    assert!(!offered(&later).contains(&first.items[0].schedule) && !offered(&later).is_empty());
    let carried = later.attribute("#turn-off [name=cursor]", "value").expect("its cursor");
    let gone = first.items[0].schedule.as_str();
    let posted = [("date", "2030-01-07"), ("cursor", &carried), ("schedule", gone), ("note", " "), ("confirm", "yes")];
    let refused = console.preview("/calendar/overrides", &posted).await;
    assert!(refused.text("refused").is_some(), "{}", refused.html.html());
    assert_eq!(offered(&refused), offered(&later));
    assert_eq!(texts(&refused, "#turn-off label.choice:has(input[checked])"), [gone]);
}
