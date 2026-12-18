//! The task waits `check` refuses: one it cannot keep, or one that can never be met.

use downbeat::prelude::*;

use super::{assert_reported, never_named, other, plain, problems_of};

fn done_within_wait(pipeline: &mut Pipeline) {
    pipeline.task(plain).waits_for(other.done_within(1.hours()));
    pipeline.task(other);
}

fn waits_for_itself(pipeline: &mut Pipeline) {
    pipeline.task(plain).waits_for(plain.done_on_same_date());
}

fn waits_for_an_unnamed_task(pipeline: &mut Pipeline) {
    pipeline.task(plain).waits_for(never_named.done_on_same_date());
}

fn needs_and_waits_for_one_task(pipeline: &mut Pipeline) {
    pipeline.task(plain).needs(other.done_on_same_date()).waits_for(other.done_on_same_date());
    pipeline.task(other);
}

fn a_circle_of_waits(pipeline: &mut Pipeline) {
    pipeline.task(plain).waits_for(other.done_on_same_date());
    pipeline.task(other).needs(never_named.done_on_same_date());
    pipeline.task(never_named).after(plain);
}

#[test]
fn check_refuses_a_wait_it_cannot_keep() {
    assert_reported(
        &problems_of(&[("p", done_within_wait)]),
        "plain: it waits for other done within 1h; a wait takes other.done_on_same_date() only",
    );
    assert_reported(&problems_of(&[("p", waits_for_itself)]), "plain: a task cannot wait for itself");
    assert_reported(
        &problems_of(&[("p", waits_for_an_unnamed_task)]),
        "plain: it waits for 'never_named', which is named in no pipeline",
    );
    assert_reported(
        &problems_of(&[("p", needs_and_waits_for_one_task)]),
        "plain: it both needs and waits for other; keep one",
    );
    assert_reported(
        &problems_of(&[("p", a_circle_of_waits)]),
        "other: other needs never_named done on the same date, never_named runs only after plain and plain waits \
         for other to succeed for the same date, so none of them can succeed first: each of their runs is skipped, \
         expires or is never created. Remove one of these needs, waits or links",
    );
}
