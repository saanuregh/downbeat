//! Who may do what: grants, to a person or a provider group, of a scope on a scheduler. A person's
//! scope is the highest any grant gives them; the first administrators from the configuration
//! administer every scheduler, so the console is never locked. A grant that lists pipelines gives
//! nothing, because a scheduler token covers every job.

use downbeat_api::Scope;

use crate::config::Config;
use crate::store::{Grant, Person};

/// Whether this person is one of the configured first administrators.
pub(crate) fn first_administrator(config: &Config, person: &Person) -> bool {
    config.local || config.first_administrators.iter().any(|email| email.eq_ignore_ascii_case(&person.email))
}

/// Whether this person holds the scope `needed` on a scheduler.
pub(crate) fn holds(config: &Config, person: &Person, grants: &[Grant], scheduler: &str, needed: Scope) -> bool {
    first_administrator(config, person)
        || grants.iter().any(|grant| {
            grant.scheduler == scheduler
                && grant.pipelines.is_none()
                && grant.scope.parse::<Scope>().is_ok_and(|scope| scope >= needed)
        })
}

/// Whether this person administers a scheduler: only they may change who may do what on it.
pub(crate) fn administers(config: &Config, person: &Person, grants: &[Grant], scheduler: &str) -> bool {
    holds(config, person, grants, scheduler, Scope::Administer)
}

/// The highest scope a person has on a scheduler, for the screens to show only what they may do.
pub(crate) fn highest(config: &Config, person: &Person, grants: &[Grant], scheduler: &str) -> Option<Scope> {
    [Scope::Administer, Scope::Operate, Scope::Read]
        .into_iter()
        .find(|scope| holds(config, person, grants, scheduler, *scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let mut config = Config::local(None, "http://127.0.0.1:7400").unwrap();
        config.local = false;
        config.first_administrators = vec!["boss@example.com".into()];
        config
    }

    fn person(email: &str, groups: &[&str]) -> Person {
        Person {
            person_id: 1,
            email: email.into(),
            name: email.into(),
            groups: groups.iter().map(|g| (*g).to_owned()).collect(),
        }
    }

    fn grant(scope: &str, pipelines: Option<&[&str]>) -> Grant {
        Grant {
            grant_id: 1,
            to_person: Some("asha@example.com".into()),
            to_group: None,
            scheduler: "prod".into(),
            scope: scope.into(),
            pipelines: pipelines.map(|list| list.iter().map(|p| (*p).to_owned()).collect()),
            created_by: "boss".into(),
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn no_grant_means_nothing() {
        let asha = person("asha@example.com", &[]);
        assert!(!holds(&config(), &asha, &[], "prod", Scope::Read));
        assert_eq!(highest(&config(), &asha, &[], "prod"), None);
    }

    #[test]
    fn first_administrators_administer_everything() {
        assert!(administers(&config(), &person("boss@example.com", &[]), &[], "prod"));
    }

    #[test]
    fn the_highest_grant_on_the_scheduler_decides() {
        let grants = [
            grant("read", None),
            grant("operate", None),
            Grant { scheduler: "uat".into(), ..grant("administer", None) },
        ];
        let asha = person("asha@example.com", &[]);
        assert!(holds(&config(), &asha, &grants, "prod", Scope::Read));
        assert!(holds(&config(), &asha, &grants, "prod", Scope::Operate));
        assert!(!holds(&config(), &asha, &grants, "prod", Scope::Administer), "a grant on another scheduler");
        assert_eq!(highest(&config(), &asha, &grants, "prod"), Some(Scope::Operate));
        assert!(administers(&config(), &asha, &grants, "uat"));
    }

    #[test]
    fn a_grant_that_lists_pipelines_gives_nothing() {
        let grants = [
            grant("read", None),
            grant("administer", Some(&["eod"])),
            Grant { to_person: None, to_group: Some("ops".into()), ..grant("operate", Some(&[])) },
        ];
        let asha = person("asha@example.com", &["ops"]);
        assert_eq!(highest(&config(), &asha, &grants, "prod"), Some(Scope::Read));
        assert!(!holds(&config(), &asha, &grants, "prod", Scope::Operate));
        assert!(!administers(&config(), &asha, &grants, "prod"));
    }
}
