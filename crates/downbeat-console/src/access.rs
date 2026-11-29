//! Who may do what: the configuration's grants, to a person or a provider group, of a scope on a
//! whole scheduler. A person's scope is the highest any grant gives them; the first administrators
//! from the configuration administer every scheduler, so the console is never locked. Grants are
//! read on every request, so a grant removed from the file stops counting once the console restarts.

use downbeat_api::Scope;

use crate::config::{Config, Grant, Grantee};
use crate::session::Person;

/// Whether this person is one of the configured first administrators.
pub(crate) fn first_administrator(config: &Config, person: &Person) -> bool {
    config.local || config.first_administrators.iter().any(|email| email.eq_ignore_ascii_case(&person.email))
}

fn reaches(grant: &Grant, person: &Person) -> bool {
    match &grant.to {
        Grantee::Person(email) => email.eq_ignore_ascii_case(&person.email),
        Grantee::Group(group) => person.groups.contains(group),
    }
}

/// Whether this person holds the scope `needed` on a scheduler.
pub(crate) fn holds(config: &Config, person: &Person, scheduler: &str, needed: Scope) -> bool {
    first_administrator(config, person)
        || config
            .grants
            .iter()
            .any(|grant| grant.scheduler == scheduler && grant.scope >= needed && reaches(grant, person))
}

/// The highest scope a person has on a scheduler, for the screens to show only what they may do.
pub(crate) fn highest(config: &Config, person: &Person, scheduler: &str) -> Option<Scope> {
    [Scope::Administer, Scope::Operate, Scope::Read].into_iter().find(|scope| holds(config, person, scheduler, *scope))
}

/// The groups that some grant names: the only ones a session needs to keep.
pub(crate) fn granted_groups(config: &Config, groups: Vec<String>) -> Vec<String> {
    groups
        .into_iter()
        .filter(|group| config.grants.iter().any(|grant| matches!(&grant.to, Grantee::Group(named) if named == group)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(grants: Vec<Grant>) -> Config {
        let mut config = Config::local(None, "http://127.0.0.1:7400").unwrap();
        config.local = false;
        config.first_administrators = vec!["boss@example.com".into()];
        config.grants = grants;
        config
    }

    fn person(email: &str, groups: &[&str]) -> Person {
        Person { email: email.into(), name: email.into(), groups: groups.iter().map(|g| (*g).to_owned()).collect() }
    }

    fn grant(scheduler: &str, to: Grantee, scope: Scope) -> Grant {
        Grant { scheduler: scheduler.into(), to, scope }
    }

    #[test]
    fn no_grant_means_nothing() {
        let asha = person("asha@example.com", &[]);
        assert!(!holds(&config(vec![]), &asha, "prod", Scope::Read));
        assert_eq!(highest(&config(vec![]), &asha, "prod"), None);
    }

    #[test]
    fn first_administrators_administer_everything() {
        assert_eq!(highest(&config(vec![]), &person("Boss@example.com", &[]), "prod"), Some(Scope::Administer));
    }

    #[test]
    fn the_highest_grant_on_the_scheduler_decides() {
        let config = config(vec![
            grant("prod", Grantee::Person("Asha@example.com".into()), Scope::Read),
            grant("prod", Grantee::Group("ops".into()), Scope::Operate),
            grant("uat", Grantee::Person("asha@example.com".into()), Scope::Administer),
        ]);
        let asha = person("asha@example.com", &["ops"]);
        assert!(holds(&config, &asha, "prod", Scope::Operate));
        assert!(!holds(&config, &asha, "prod", Scope::Administer), "a grant on another scheduler");
        assert_eq!(highest(&config, &asha, "prod"), Some(Scope::Operate));
        assert_eq!(highest(&config, &asha, "uat"), Some(Scope::Administer));
        assert_eq!(highest(&config, &person("asha@example.com", &[]), "prod"), Some(Scope::Read), "not in ops");
        assert_eq!(highest(&config, &person("ravi@example.com", &["dev"]), "prod"), None);
    }

    #[test]
    fn a_session_keeps_only_the_groups_a_grant_names() {
        let config = config(vec![grant("prod", Grantee::Group("ops".into()), Scope::Read)]);
        assert_eq!(granted_groups(&config, vec!["staff".into(), "ops".into(), "all".into()]), ["ops"]);
    }
}
