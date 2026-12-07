//! A job's dates: which dates it has (its `dates` rule, or the one a dated follower takes from
//! its parents), when a date is ready (its `not_before` rule), by when its runs must start (its
//! `not_after` rule), and which date a dated run is for when nobody names one (the default date),
//! or when a schedule asks for the date before.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::registry::{Problems, RegisteredJob, Registry};
use crate::schedule::{CompiledSchedule, DateIs, DatesRule, NotBeforeRule, Occurrence};

/// A dated follower without a `dates` rule takes its dated parents' rule, so a backfill of it alone
/// passes over the dates its parents do not have. Resolved once every pipeline is
/// read, since a parent may be named after its child; a follower's follower takes it too. A rule
/// that takes the input is not taken: the follower's input is another type.
pub(crate) fn inherit_dates(jobs: &mut BTreeMap<&'static str, RegisteredJob>, problems: &mut Problems) {
    let mut inherited = HashMap::new();
    let names: Vec<&'static str> = jobs.keys().copied().collect();
    for name in names {
        rule_of(name, jobs, &mut inherited, &mut Vec::new(), problems);
    }
    for (name, found) in inherited {
        if let (Some((rule, parent)), Some(job)) = (found, jobs.get_mut(name)) {
            job.dates = Some(rule);
            job.dates_from = Some(parent);
        }
    }
}

/// The rule a job's dates follow, which its children take: its own `dates` rule, or for a dated
/// follower without one, the one rule its dated parents follow, with the parent it is from.
/// Parents with no rule, or one that takes the input, have every date here, so they do not count;
/// two different rules are a problem.
fn rule_of(
    name: &'static str,
    jobs: &BTreeMap<&'static str, RegisteredJob>,
    inherited: &mut HashMap<&'static str, Option<(DatesRule, &'static str)>>,
    path: &mut Vec<&'static str>,
    problems: &mut Problems,
) -> Option<DatesRule> {
    let job = jobs.get(name).filter(|job| job.spec.dated)?;
    if let Some(own) = &job.dates {
        return (!own.uses_input).then(|| own.clone());
    }
    if let Some(found) = inherited.get(name) {
        return found.as_ref().map(|(rule, _)| rule.clone());
    }
    // A cycle is reported by `check_graph`.
    if path.contains(&name) {
        return None;
    }
    let link = job.link.as_ref()?;
    path.push(name);
    let mut rules: Vec<(DatesRule, &'static str)> = Vec::new();
    for parent in &link.parents {
        if let Some(rule) = rule_of(parent, jobs, inherited, path, problems)
            && !rules.iter().any(|(seen, _)| seen.is_same_rule(&rule))
        {
            rules.push((rule, parent));
        }
    }
    path.pop();
    if rules.len() > 1 {
        let list: Vec<String> = rules.iter().map(|(rule, parent)| format!("{} from {parent}", rule.name)).collect();
        problems.add(
            name,
            format!("follows parents with different dates rules ({}); give it #[job(dates = …)]", list.join(", ")),
        );
        rules.clear();
    }
    let found = rules.pop();
    inherited.insert(name, found.clone());
    found.map(|(rule, _)| rule)
}

/// How many days before a date the latest of a job's dates is looked for.
const LOOK_BACK_DAYS: usize = 31;

impl Registry {
    /// Why a date is not one of the job's: the reason its `dates` rule turns it off. `None` when
    /// it is one, and when the rule takes the input and `input` is `None`, not known yet: such a
    /// date counts as the job's until the run is prepared.
    pub(crate) async fn date_off(
        &self,
        job: &RegisteredJob,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<Option<String>, String> {
        let Some(rule) = job.dates.as_ref().filter(|rule| !rule.uses_input || input.is_some()) else {
            return Ok(None);
        };
        match rule.call(date, input, &self.dependencies).await? {
            DateIs::Off(reason) => Ok(Some(reason)),
            DateIs::Open => Ok(None),
        }
    }

    /// Whether a date is one of the job's: its `dates` rule, if it has one, does not turn it off.
    pub(crate) async fn has_date(
        &self,
        job: &RegisteredJob,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<bool, String> {
        Ok(self.date_off(job, date, input).await?.is_none())
    }

    /// Whether a date is not one of the named job's, for a `done_on_same_date()` need on it: the
    /// needed job's input is not known here, so a rule that takes the input cannot say.
    pub(crate) async fn needed_date_off(&self, needed: &str, date: NaiveDate) -> Result<bool, String> {
        match self.job(needed) {
            Some(job) => Ok(!self.has_date(job, date, None).await?),
            None => Ok(false),
        }
    }

    /// The time a run for this date may start, by the job's `not_before` rule: `None` for any
    /// time, and when the rule takes the input and `input` is `None`, not known yet.
    pub(crate) async fn not_before_at(
        &self,
        job: &RegisteredJob,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<Option<DateTime<Utc>>, String> {
        self.time_by(job.spec.not_before.as_ref(), date, input).await
    }

    /// The latest time a run for this date may start, by the job's `not_after` rule: `None` for
    /// no latest time, and when the rule takes the input and `input` is `None`, not known yet.
    pub(crate) async fn not_after_at(
        &self,
        job: &RegisteredJob,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<Option<DateTime<Utc>>, String> {
        self.time_by(job.spec.not_after.as_ref(), date, input).await
    }

    /// The time a `not_before` or `not_after` rule gives a date: `None` without a rule, and when
    /// the rule takes the input and `input` is `None`.
    async fn time_by(
        &self,
        rule: Option<&NotBeforeRule>,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<Option<DateTime<Utc>>, String> {
        match rule.filter(|rule| !rule.uses_input || input.is_some()) {
            Some(rule) => rule.call(date, input, &self.dependencies).await,
            None => Ok(None),
        }
    }

    /// The date a run that names none is for: the latest of the job's dates on or before today, in
    /// the definition's zone, that is ready by `now`.
    pub(crate) async fn default_date(
        &self,
        job: &RegisteredJob,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<NaiveDate, String> {
        let today = now.with_timezone(&self.zone).date_naive();
        latest_ready_date(
            today,
            now,
            |date| self.has_date(job, date, input),
            |date| self.not_before_at(job, date, input),
        )
        .await
    }

    /// For `.for_previous_date()`: the latest of the job's dates before this one, ready or not.
    async fn previous_date(
        &self,
        job: &RegisteredJob,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<NaiveDate, String> {
        latest_date(date.pred_opt().unwrap_or(date), |date| self.has_date(job, date, input)).await
    }

    /// The date a schedule's run for this occurrence is for: `None` for an undated job, otherwise
    /// the occurrence's date, or with `.for_previous_date()` the job's date before it, for the
    /// input the schedule gives the occurrence.
    pub(crate) async fn occurrence_date(
        &self,
        job: &RegisteredJob,
        schedule: &CompiledSchedule,
        occurrence: &Occurrence,
    ) -> Result<Option<NaiveDate>, String> {
        if !job.spec.dated {
            return Ok(None);
        }
        if schedule.for_previous_date {
            let input = match &job.dates {
                Some(rule) if rule.uses_input => Some(schedule.input_for(occurrence)?),
                _ => None,
            };
            return self.previous_date(job, occurrence.date(), input.as_ref()).await.map(Some);
        }
        Ok(Some(occurrence.date()))
    }

    /// The date a start of this job with this input is for: `None` for an undated job, which
    /// ignores a date it is given here (the RPC and `run-once` refuse one first);
    /// otherwise the date asked for, or the default date.
    pub(crate) async fn start_date(
        &self,
        job: &RegisteredJob,
        asked: Option<NaiveDate>,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<Option<NaiveDate>, String> {
        if !job.spec.dated {
            return Ok(None);
        }
        match asked {
            Some(date) => Ok(Some(date)),
            None => self.default_date(job, input, now).await.map(Some),
        }
    }

    /// The date a run's `dates`, `not_before` and `not_after` rules look at: a dated run's own, and an
    /// undated run's due date, in its schedule's zone as the schedule planned it, otherwise in the
    /// definition's. Not its creation date: a schedule that catches up after midnight, or fires in
    /// another zone, creates the run on a different date than the one it planned.
    pub(crate) fn date_of_run(
        &self,
        for_date: Option<NaiveDate>,
        due_at: DateTime<Utc>,
        schedule: Option<&str>,
    ) -> NaiveDate {
        let zone = schedule.and_then(|name| self.schedules.get(name)).map_or(self.zone, |schedule| schedule.zone);
        for_date.unwrap_or_else(|| due_at.with_timezone(&zone).date_naive())
    }
}

/// The latest date on or before `from` that `valid` accepts and whose ready time (`None` for any
/// time) is not after `now`; `from` itself when none of them is, as [`latest_date`].
async fn latest_ready_date<F, Valid, G, Ready>(
    from: NaiveDate,
    now: DateTime<Utc>,
    mut valid: F,
    mut ready_at: G,
) -> Result<NaiveDate, String>
where
    F: FnMut(NaiveDate) -> Valid,
    Valid: Future<Output = Result<bool, String>>,
    G: FnMut(NaiveDate) -> Ready,
    Ready: Future<Output = Result<Option<DateTime<Utc>>, String>>,
{
    for date in from.iter_days().rev().take(LOOK_BACK_DAYS + 1) {
        if valid(date).await? && ready_at(date).await?.is_none_or(|ready| ready <= now) {
            return Ok(date);
        }
    }
    Ok(from)
}

/// The latest date on or before `from` that `valid` accepts, looking back [`LOOK_BACK_DAYS`] days;
/// `from` itself when none of them is.
async fn latest_date<F, Valid>(from: NaiveDate, valid: F) -> Result<NaiveDate, String>
where
    F: FnMut(NaiveDate) -> Valid,
    Valid: Future<Output = Result<bool, String>>,
{
    latest_ready_date(from, DateTime::<Utc>::MIN_UTC, valid, |_| std::future::ready(Ok(None))).await
}

#[cfg(test)]
mod tests {
    use super::{latest_date, latest_ready_date};
    use chrono::{DateTime, Datelike as _, NaiveDate, Utc, Weekday};

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    async fn latest(from: &str, valid: impl Fn(NaiveDate) -> bool) -> NaiveDate {
        latest_date(date(from), |day| std::future::ready(Ok(valid(day)))).await.unwrap()
    }

    #[tokio::test]
    async fn the_latest_date_is_the_first_valid_one_looking_back() {
        let weekdays = |day: NaiveDate| !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        assert_eq!(latest("2030-01-07", weekdays).await, date("2030-01-07"), "a Monday is its own");
        assert_eq!(latest("2030-01-06", weekdays).await, date("2030-01-04"), "a Sunday goes back to Friday");
        assert_eq!(latest("2030-03-01", |day| day.day() == 31).await, date("2030-01-31"), "across months");
    }

    #[tokio::test]
    async fn with_no_valid_date_in_the_look_back_the_start_date_stands() {
        assert_eq!(latest("2030-01-07", |_| false).await, date("2030-01-07"));
        // 31 days back is still looked at; 32 is not.
        assert_eq!(latest("2030-02-01", |day| day == date("2030-01-01")).await, date("2030-01-01"));
        assert_eq!(latest("2030-02-02", |day| day == date("2030-01-01")).await, date("2030-02-02"));
    }

    #[tokio::test]
    async fn a_failing_rule_is_an_error() {
        let failed = latest_date(date("2030-01-07"), |_| std::future::ready(Err("no calendar".to_owned()))).await;
        assert_eq!(failed, Err("no calendar".to_owned()));
    }

    /// A date is ready at 18:00 UTC on itself, as a session after its close.
    fn after_close(day: NaiveDate) -> Option<DateTime<Utc>> {
        day.and_hms_opt(18, 0, 0).map(|at| at.and_utc())
    }

    async fn latest_ready(from: &str, now: &str, ready_at: impl Fn(NaiveDate) -> Option<DateTime<Utc>>) -> NaiveDate {
        let now = DateTime::parse_from_rfc3339(now).unwrap().to_utc();
        let weekdays = |day: NaiveDate| !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        latest_ready_date(
            date(from),
            now,
            |day| std::future::ready(Ok(weekdays(day))),
            |day| std::future::ready(Ok(ready_at(day))),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_latest_ready_date_passes_over_a_valid_date_whose_time_has_not_come() {
        let monday = "2030-01-07";
        assert_eq!(latest_ready(monday, "2030-01-07T17:59:00Z", after_close).await, date("2030-01-04"), "before");
        assert_eq!(latest_ready(monday, "2030-01-07T18:00:00Z", after_close).await, date(monday), "at the time");
        assert_eq!(latest_ready(monday, "2030-01-07T09:00:00Z", |_| None).await, date(monday), "no time: any time");
        assert_eq!(
            latest_ready("2030-01-06", "2030-01-06T20:00:00Z", after_close).await,
            date("2030-01-04"),
            "a Sunday goes back to Friday, which is ready"
        );
        let never = |_| Some(DateTime::<Utc>::MAX_UTC);
        assert_eq!(latest_ready(monday, "2030-01-07T09:00:00Z", never).await, date(monday), "none ready: the start");
    }
}
