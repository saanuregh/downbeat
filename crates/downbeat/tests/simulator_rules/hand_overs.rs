//! A task a link starts through `.when_changed()` and that waits for another task: only the newest
//! hand-over runs. An older child ends `replaced` once a newer one of its stream counts, keeps
//! waiting while a newer one has not been looked at, and runs when the newer one is not taken.
//! The stream is one parent input, one value under `one_at_a_time_per`, and not a dry run; a
//! person's run is outside it, and a link without `.when_changed()` runs every child.

use downbeat::date;
use downbeat::prelude::*;
use downbeat::rpc::types::{QueuedBecause, RunStatus, RunView, SkippedBecause};
use downbeat::testing::{Pause, Simulator};
use uuid::Uuid;

#[task]
async fn insert_bars(_run: Run, _date: ForDate, _dry_run: DryRun) -> TaskResult<()> {
    Ok(())
}

/// Hands over the prices it read from `source`; each test's stub says which.
#[task]
async fn archive_prices(_run: Run, _date: ForDate, _dry_run: DryRun, source: u32) -> TaskResult<u32> {
    Ok(source)
}

#[task]
async fn upsert_prices(_run: Run, _dry_run: DryRun, prices: u32) -> TaskResult<()> {
    let _ = prices;
    Ok(())
}

/// A quote for one account, whose runs take turns by account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Quote {
    account: String,
    price: u32,
}

#[task]
async fn read_quote(_run: Run, _date: ForDate) -> TaskResult<Quote> {
    Ok(Quote { account: "north".into(), price: 0 })
}

#[task]
async fn post_quote(_run: Run, quote: Quote) -> TaskResult<()> {
    let _ = quote;
    Ok(())
}

/// No prices: the link is not taken.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn has_prices(prices: &u32) -> bool {
    *prices != 0
}

/// One is a price `upsert_prices` refuses.
#[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
fn not_one(prices: &u32) -> bool {
    *prices != 1
}

fn end_of_day(date: Date) -> civil::DateTime {
    date.to_datetime(time!("23:30"))
}

/// A Thursday.
const DAY: Date = date!("2026-12-17");

fn at(time: civil::Time) -> civil::DateTime {
    DAY.to_datetime(time)
}

/// `upsert_prices` follows `archive_prices` through `.when_changed()`, or not, and waits for
/// `insert_bars`; `post_quote` follows `read_quote` the same way, one account at a time.
fn prices(when_changed: bool) -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("prices", move |p| {
        p.task(insert_bars);
        p.task(archive_prices);
        let upsert = p.task(upsert_prices).accepts(not_one);
        let upsert = if when_changed {
            upsert.after(archive_prices.when(has_prices).when_changed())
        } else {
            upsert.after(archive_prices.when(has_prices))
        };
        upsert.waits_for(insert_bars.done_on_same_date()).start_by(end_of_day);
        p.task(read_quote);
        p.task(post_quote)
            .one_at_a_time_per("account")
            .after(read_quote.when_changed())
            .waits_for(insert_bars.done_on_same_date());
    });
    definition
}

fn simulator(when_changed: bool) -> Simulator {
    Simulator::stubbed(prices(when_changed), at(time!("19:00"))).unwrap()
}

/// `archive_prices` reads source 1 and hands over `prices`: the child its success starts.
async fn hand_over(sim: &mut Simulator, prices: u32) -> Uuid {
    hand_over_from(sim, 1, prices, false).await
}

async fn hand_over_from(sim: &mut Simulator, source: u32, prices: u32, dry_run: bool) -> Uuid {
    sim.stub_ok(archive_prices, prices);
    let start = sim.start(archive_prices, source).for_date(DAY);
    let start = if dry_run { start.dry_run() } else { start };
    let parent = start.await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(parent).unwrap().status, RunStatus::Succeeded);
    sim.runs_of(upsert_prices).last().unwrap().run_id
}

/// Records `insert_bars`'s success for `date`, which wakes the children that wait for it.
async fn insert(sim: &mut Simulator, date: Date) {
    sim.start(insert_bars, ()).for_date(date).await.unwrap();
    sim.run_until_idle().await;
}

/// Pauses `upsert_prices`, so the children made meanwhile are not looked at.
fn pause(sim: &mut Simulator) {
    sim.pause(Pause::task(upsert_prices)).unwrap();
}

async fn resume(sim: &mut Simulator) {
    sim.resume(Pause::task(upsert_prices)).unwrap();
    sim.run_until_idle().await;
}

fn view(sim: &Simulator, run: Uuid) -> RunView {
    sim.run(run).unwrap()
}

fn short(run: Uuid) -> String {
    run.simple().to_string()[24..].to_owned()
}

fn assert_replaced(sim: &Simulator, run: Uuid, by: Uuid) {
    let replaced = view(sim, run);
    assert_eq!((replaced.status, replaced.skipped_because), (RunStatus::Skipped, Some(SkippedBecause::Replaced)));
    let reason = format!("Skipped: replaced by run {}, a newer hand-over from archive_prices.", short(by));
    assert_eq!(replaced.reason, reason);
    assert_eq!(replaced.calls, 0);
}

fn assert_ran(sim: &Simulator, run: Uuid) {
    let ran = view(sim, run);
    assert_eq!((ran.status, ran.calls), (RunStatus::Succeeded, 1), "{}", ran.reason);
}

const NOT_LOOKED_AT: &str = "Waiting: a newer hand-over from archive_prices has not been looked at yet. This run goes \
                             only if that one is not taken.";

#[tokio::test]
async fn only_the_newest_hand_over_runs() {
    for newer_first in [false, true] {
        let mut sim = simulator(true);
        let first = hand_over(&mut sim, 10).await;
        sim.advance_to(at(time!("19:01"))).await;
        let second = hand_over(&mut sim, 11).await;
        sim.advance_to(at(time!("19:02"))).await;
        let third = if newer_first {
            // The newest is made but not looked at; the wake makes the older two due after it.
            pause(&mut sim);
            let third = hand_over(&mut sim, 12).await;
            sim.advance_to(at(time!("19:03"))).await;
            insert(&mut sim, DAY).await;
            resume(&mut sim).await;
            third
        } else {
            let third = hand_over(&mut sim, 12).await;
            assert_eq!(view(&sim, first).queued_because, Some(QueuedBecause::WaitingForTask));
            sim.advance_to(at(time!("19:03"))).await;
            insert(&mut sim, DAY).await;
            third
        };
        assert_replaced(&sim, first, third);
        assert_replaced(&sim, second, third);
        assert_ran(&sim, third);
    }
}

#[tokio::test]
async fn a_newer_child_not_yet_looked_at_does_not_replace() {
    for newer_first in [false, true] {
        let mut sim = simulator(true);
        let older = if newer_first {
            let older = hand_over(&mut sim, 10).await;
            pause(&mut sim);
            older
        } else {
            pause(&mut sim);
            hand_over(&mut sim, 10).await
        };
        sim.advance_to(at(time!("19:01"))).await;
        let newer = hand_over(&mut sim, 0).await;
        resume(&mut sim).await;
        let waiting = view(&sim, older);
        assert_eq!(waiting.queued_because, Some(QueuedBecause::WaitingForTask));
        if newer_first {
            assert!(waiting.reason.starts_with("Waiting for insert_bars to succeed"), "{}", waiting.reason);
        } else {
            assert_eq!(waiting.reason, NOT_LOOKED_AT, "the older one was looked at first");
        }
        assert_eq!(view(&sim, newer).skipped_because, Some(SkippedBecause::LinkNotTaken));

        sim.advance_to(at(time!("19:02"))).await;
        insert(&mut sim, DAY).await;
        assert_ran(&sim, older);
    }
}

#[tokio::test]
async fn a_newer_child_skipped_as_unchanged_replaces() {
    for newer_first in [false, true] {
        let mut sim = simulator(true);
        insert(&mut sim, DAY).await;
        let applied = hand_over(&mut sim, 10).await;
        assert_ran(&sim, applied);

        sim.advance_to(at(time!("19:01"))).await;
        pause(&mut sim);
        let older = hand_over(&mut sim, 11).await;
        if newer_first {
            // A hand-over the link does not take, not looked at, holds the older one at its first
            // look, so the newer one made after it is looked at first.
            hand_over(&mut sim, 0).await;
            resume(&mut sim).await;
            assert_eq!(view(&sim, older).reason, NOT_LOOKED_AT);
            pause(&mut sim);
        }
        sim.advance_to(at(time!("19:02"))).await;
        let newer = hand_over(&mut sim, 10).await;
        resume(&mut sim).await;
        let unchanged = view(&sim, newer);
        assert_eq!(unchanged.skipped_because, Some(SkippedBecause::ParentOutputUnchanged), "{}", unchanged.reason);
        if !newer_first {
            assert_eq!(view(&sim, older).reason, NOT_LOOKED_AT, "the older one was looked at first");
        }

        sim.advance_to(at(time!("19:10"))).await;
        assert_replaced(&sim, older, newer);
    }
}

#[tokio::test]
async fn a_newer_child_its_link_does_not_take_leaves_the_older_one() {
    // A price of one: `accepts` skips it. No prices, which the link's `.when` rule skips, is
    // `a_newer_child_not_yet_looked_at_does_not_replace`.
    for older_first in [false, true] {
        let mut sim = simulator(true);
        if !older_first {
            pause(&mut sim);
        }
        let older = hand_over(&mut sim, 10).await;
        sim.advance_to(at(time!("19:01"))).await;
        let newer = hand_over(&mut sim, 1).await;
        resume(&mut sim).await;
        assert_eq!(view(&sim, newer).skipped_because, Some(SkippedBecause::NotAccepted));

        sim.advance_to(at(time!("19:02"))).await;
        insert(&mut sim, DAY).await;
        assert_ran(&sim, older);
    }
}

#[tokio::test]
async fn one_values_child_does_not_replace_anothers() {
    let mut sim = simulator(true);
    let mut children = Vec::new();
    for (minute, account, price) in
        [(time!("19:00"), "north", 1), (time!("19:01"), "south", 2), (time!("19:02"), "north", 3)]
    {
        sim.advance_to(at(minute)).await;
        sim.stub_ok(read_quote, Quote { account: account.into(), price });
        sim.start(read_quote, ()).for_date(DAY).await.unwrap();
        sim.run_until_idle().await;
        children.push(sim.runs_of(post_quote).last().unwrap().run_id);
    }
    insert(&mut sim, DAY).await;
    let ended: Vec<_> = children.iter().map(|child| view(&sim, *child)).collect();
    assert_eq!(ended[0].skipped_because, Some(SkippedBecause::Replaced), "north's newer quote replaces it");
    assert_eq!(
        ended[0].reason,
        format!("Skipped: replaced by run {}, a newer hand-over from read_quote.", short(children[2]))
    );
    assert_eq!((ended[1].status, ended[1].calls), (RunStatus::Succeeded, 1), "{}", ended[1].reason);
    assert_eq!((ended[2].status, ended[2].calls), (RunStatus::Succeeded, 1), "{}", ended[2].reason);
}

#[tokio::test]
async fn a_persons_retry_is_not_replaced_and_does_not_replace() {
    let mut sim = simulator(true);
    let older = hand_over(&mut sim, 10).await;
    sim.advance_to(at(time!("19:01"))).await;
    let newest = hand_over(&mut sim, 11).await;
    sim.advance_to(at(time!("19:05"))).await;
    assert_replaced(&sim, older, newest);

    // A person runs the replaced prices again: newer than the newest hand-over, it does not replace it.
    sim.advance_to(at(time!("19:05:30"))).await;
    let retried = sim.start(upsert_prices, 10).for_date(DAY).actor("ana").await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(view(&sim, retried).queued_because, Some(QueuedBecause::WaitingForTask));
    insert(&mut sim, DAY).await;
    assert_ran(&sim, newest);
    assert_ran(&sim, retried);

    // A person's run waits; a newer hand-over does not replace it.
    let next = date!("2026-12-18");
    let by_hand = sim.start(upsert_prices, 10).for_date(next).actor("ana").await.unwrap().run_id();
    sim.run_until_idle().await;
    sim.stub_ok(archive_prices, 12);
    sim.start(archive_prices, 1).for_date(next).await.unwrap();
    sim.run_until_idle().await;
    let linked = sim.runs_of(upsert_prices).last().unwrap().run_id;
    assert_eq!(view(&sim, by_hand).queued_because, Some(QueuedBecause::WaitingForTask));
    insert(&mut sim, next).await;
    assert_ran(&sim, by_hand);
    assert_ran(&sim, linked);
}

#[tokio::test]
async fn a_fan_out_and_a_dry_run_are_not_replaced() {
    let mut sim = simulator(true);
    let from_one = hand_over_from(&mut sim, 1, 10, false).await;
    sim.advance_to(at(time!("19:01"))).await;
    let dry = hand_over_from(&mut sim, 1, 11, true).await;
    sim.advance_to(at(time!("19:02"))).await;
    let from_two = hand_over_from(&mut sim, 2, 12, false).await;
    assert!(view(&sim, dry).dry_run);
    insert(&mut sim, DAY).await;
    for child in [from_one, dry, from_two] {
        assert_ran(&sim, child);
    }
}

#[tokio::test]
async fn without_when_changed_every_child_runs() {
    let mut sim = simulator(false);
    let mut children = Vec::new();
    for (minute, prices) in [(time!("19:00"), 10), (time!("19:01"), 11), (time!("19:02"), 12)] {
        sim.advance_to(at(minute)).await;
        children.push(hand_over(&mut sim, prices).await);
    }
    insert(&mut sim, DAY).await;
    for child in children {
        assert_ran(&sim, child);
    }
}
