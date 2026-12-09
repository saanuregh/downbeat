//! `schedules --next`: each schedule's next fires through its rule, from the definition alone.

use crate::support;

use chrono::NaiveDate;

/// The fire lines printed under the schedule named `schedule`: the indented lines after its own.
fn fires_of<'a>(printed: &'a str, schedule: &str) -> Vec<&'a str> {
    printed
        .lines()
        .skip_while(|line| !line.starts_with(&format!("{schedule}: ")))
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .collect()
}

#[test]
fn schedules_next_prints_each_schedule_s_next_fires_through_its_rule() {
    let (ok, printed) = support::e2e_app(&["schedules", "--next", "3"]);
    assert!(ok, "{printed}");

    let fires = fires_of(&printed, "dated");
    assert_eq!(fires.len(), 3, "{printed}");
    for fire in &fires {
        let weekday = fire.split_whitespace().next().unwrap();
        assert!(!["Sat", "Sun"].contains(&weekday), "the rule skips the weekend: {printed}");
        let date: NaiveDate = fire.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert!(fire.contains(&format!("for {date}")), "a dated task's run is for the occurrence's date: {fire}");
    }
    assert_eq!(fires_of(&printed, "report").len(), 3, "{printed}");
    assert_eq!(
        fires_of(&printed, "switched_off_daily"),
        ["  never: switched_off is off in this deployment: the tests switch it off"],
        "a schedule of a task that is off never fires: {printed}"
    );
    assert!(printed.contains("Dated overrides and pauses are in the database"), "{printed}");
}
