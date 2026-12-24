//! The engine's Postgres: the URL and the password a library call or a command gives, checked and
//! turned into the database library's connect options in one place, so every pool connects the
//! same way and nothing outside these settings changes where or how it connects.

use std::ffi::OsString;
use std::fmt;

use sqlx::postgres::{PgConnectOptions, PgSslMode};

use crate::env;
use crate::process_error::ProcessError;

/// The engine's Postgres database: a `postgres://` or `postgresql://` URL with the host, port,
/// user, database and options such as `?sslmode=verify-full`, and optionally the password apart
/// from it, so the password can come from a secret of its own. `Debug` shows neither.
///
/// ```
/// let database = downbeat::Postgres::url("postgres://engine@db.internal:5432/product").password("secret");
/// # let _ = database;
/// ```
#[derive(Clone)]
pub struct Postgres {
    url: String,
    password: Option<String>,
}

impl Postgres {
    /// The database at this URL. It is read when connecting.
    #[must_use]
    pub fn url(url: impl Into<String>) -> Postgres {
        Postgres { url: url.into(), password: None }
    }

    /// The password, taken as written, with no URL-encoding. Connecting refuses it when the URL
    /// also gives a password, so the password has one place.
    #[must_use]
    pub fn password(self, password: impl Into<String>) -> Postgres {
        Postgres { password: Some(password.into()), ..self }
    }
}

impl fmt::Debug for Postgres {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Postgres").finish_non_exhaustive()
    }
}

impl From<&str> for Postgres {
    fn from(url: &str) -> Postgres {
        Postgres::url(url)
    }
}

impl From<&String> for Postgres {
    fn from(url: &String) -> Postgres {
        Postgres::url(url.as_str())
    }
}

impl From<String> for Postgres {
    fn from(url: String) -> Postgres {
        Postgres::url(url)
    }
}

/// Every variable sqlx-postgres 0.9.1 reads to fill a connection: `options/mod.rs:67-113` and
/// `options/pgpass.rs:20`. Re-check this list on every sqlx upgrade.
pub(crate) const SQLX_VARIABLES: &[&str] = &[
    "PGHOST",
    "PGPORT",
    "PGUSER",
    "PGDATABASE",
    "PGHOSTADDR",
    "PGPASSWORD",
    "PGSSLMODE",
    "PGSSLROOTCERT",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGAPPNAME",
    "PGOPTIONS",
    "PGPASSFILE",
];

/// Why a [`Postgres`] cannot be connected to. It never holds the URL or the password.
#[derive(Debug)]
pub(crate) enum ConnectionProblem {
    /// A variable the database library would read is set.
    SqlxVariable(&'static str),
    NotAUrl(url::ParseError),
    NotPostgres,
    /// The URL gives a password, and so does the separate setting.
    PasswordTwice,
    /// The database library refused the URL, such as an unknown `sslmode`.
    Options(sqlx::Error),
}

impl ConnectionProblem {
    /// The refusal a command prints, naming the variables it reads.
    pub(crate) fn for_commands(&self) -> String {
        let (url, password) = (env::DATABASE_URL, env::DATABASE_PASSWORD);
        match self {
            ConnectionProblem::SqlxVariable(variable) => format!(
                "{variable} is set; downbeat takes its Postgres settings only from {url} and {password}, so unset it"
            ),
            ConnectionProblem::NotAUrl(error) => format!("{url} is not a URL: {error}"),
            ConnectionProblem::NotPostgres => format!("{url} should start with postgres:// or postgresql://"),
            ConnectionProblem::PasswordTwice => {
                format!("{url} gives a password, and {password} is set; give the password in one place")
            }
            ConnectionProblem::Options(error) => format!("{url}: {error}"),
        }
    }
}

impl fmt::Display for ConnectionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectionProblem::SqlxVariable(variable) => write!(
                f,
                "{variable} is set; downbeat takes its Postgres settings only from the Postgres it is given, so unset it"
            ),
            ConnectionProblem::NotAUrl(error) => write!(f, "the Postgres URL is not a URL: {error}"),
            ConnectionProblem::NotPostgres => {
                f.write_str("the Postgres URL should start with postgres:// or postgresql://")
            }
            ConnectionProblem::PasswordTwice => {
                f.write_str("the Postgres URL gives a password, and so does Postgres::password; give it in one place")
            }
            ConnectionProblem::Options(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ConnectionProblem {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConnectionProblem::NotAUrl(error) => Some(error),
            ConnectionProblem::Options(error) => error.source(),
            ConnectionProblem::SqlxVariable(_) | ConnectionProblem::NotPostgres | ConnectionProblem::PasswordTwice => {
                None
            }
        }
    }
}

impl From<ConnectionProblem> for crate::Error {
    fn from(problem: ConnectionProblem) -> crate::Error {
        match problem {
            ConnectionProblem::Options(error) => crate::Error::database(error),
            problem => crate::Error::database(sqlx::Error::Configuration(Box::new(problem))),
        }
    }
}

impl Postgres {
    /// The connect options, after checking that none of [`SQLX_VARIABLES`] is among `variables`,
    /// that the URL is a Postgres URL, and that the password has one place.
    pub(crate) fn connect_options(
        &self,
        variables: impl IntoIterator<Item = OsString>,
    ) -> Result<PgConnectOptions, ConnectionProblem> {
        if let Some(variable) = variables.into_iter().find_map(|name| {
            SQLX_VARIABLES.iter().copied().find(|variable| name.as_encoded_bytes() == variable.as_bytes())
        }) {
            return Err(ConnectionProblem::SqlxVariable(variable));
        }
        let mut url = url::Url::parse(&self.url).map_err(ConnectionProblem::NotAUrl)?;
        if !matches!(url.scheme(), "postgres" | "postgresql") {
            return Err(ConnectionProblem::NotPostgres);
        }
        let url_password = url.password().is_some() || url.query_pairs().any(|(key, _)| key == "password");
        // Given before the library parses the URL, since its parse reads the pgpass files when no
        // password is set yet; empty and none are the same to every authentication method.
        match (&self.password, url_password) {
            (Some(_), true) => return Err(ConnectionProblem::PasswordTwice),
            (password, false) => {
                url.query_pairs_mut().append_pair("password", password.as_deref().unwrap_or(""));
            }
            (None, true) => {}
        }
        url.as_str().parse().map_err(ConnectionProblem::Options)
    }

    /// [`Postgres::connect_options`], checked against this process's variables.
    pub(crate) fn connect_options_here(&self) -> Result<PgConnectOptions, ConnectionProblem> {
        self.connect_options(std::env::vars_os().map(|(name, _)| name))
    }
}

/// The engine's database from `DOWNBEAT_DATABASE_URL` and `DOWNBEAT_DATABASE_PASSWORD`, for the
/// commands; a refusal names the variable, never its value.
pub(crate) fn from_environment() -> Result<PgConnectOptions, ProcessError> {
    let url = env::text(env::DATABASE_URL).map_err(ProcessError::Refused)?.ok_or_else(|| {
        ProcessError::Refused(format!(
            "set {} to the product's Postgres; the engine's tables are in its `downbeat` schema",
            env::DATABASE_URL
        ))
    })?;
    let mut postgres = Postgres::url(&url);
    if let Some(password) = env::text(env::DATABASE_PASSWORD).map_err(ProcessError::Refused)? {
        postgres = postgres.password(password);
    }
    let options = postgres.connect_options_here().map_err(|problem| ProcessError::Refused(problem.for_commands()))?;
    if let Some(host) = unencrypted_remote_host(&url, &options) {
        tracing::warn!(
            host,
            ssl_mode = ?options.get_ssl_mode(),
            "connecting to a non-loopback Postgres without required TLS; add ?sslmode=verify-full (or sslmode=require) to DOWNBEAT_DATABASE_URL"
        );
    }
    Ok(options)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_matches(|c| c == '[' || c == ']');
    bare.is_empty()
        || bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Returns the TCP host or `hostaddr` when connecting to a non-loopback Postgres without required
/// TLS, matching `sqlx-postgres 0.9.1`'s connection precedence (`socket`, then `hostaddr`, then
/// `host`).
fn unencrypted_remote_host(raw_url: &str, options: &PgConnectOptions) -> Option<String> {
    if options.get_socket().is_some()
        || options.get_host().starts_with('/')
        || !matches!(options.get_ssl_mode(), PgSslMode::Disable | PgSslMode::Allow | PgSslMode::Prefer)
    {
        return None;
    }
    let hostaddr = url::Url::parse(raw_url)
        .ok()
        .and_then(|parsed| parsed.query_pairs().filter(|(k, _)| k == "hostaddr").last().map(|(_, v)| v.into_owned()));
    let target = hostaddr.as_deref().unwrap_or_else(|| options.get_host());
    (!is_loopback_host(target)).then(|| target.to_owned())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{ConnectionProblem, Postgres, SQLX_VARIABLES};

    fn options(postgres: &Postgres) -> Result<sqlx::postgres::PgConnectOptions, ConnectionProblem> {
        postgres.connect_options([OsString::from("PATH"), OsString::from("HOME")])
    }

    /// The options' own `Debug`, the only place the password shows: there is no getter for it.
    fn password_in(postgres: &Postgres) -> String {
        let shown = format!("{:?}", options(postgres).unwrap());
        let start = shown.find("password: ").expect("the options show a password field");
        shown[start..].split(", ").next().unwrap().to_owned()
    }

    #[test]
    fn only_postgres_urls_are_accepted() {
        for url in ["postgres://u@h:5432/db", "postgresql://u@h/db"] {
            let options = options(&Postgres::url(url)).unwrap();
            assert_eq!((options.get_host(), options.get_database()), ("h", Some("db")), "{url}");
        }
        for url in ["mysql://u@h/db", "http://h/db"] {
            let problem = options(&Postgres::url(url)).unwrap_err();
            assert!(matches!(problem, ConnectionProblem::NotPostgres), "{url}: {problem:?}");
        }
        let problem = options(&Postgres::url("host=h dbname=db")).unwrap_err();
        assert!(matches!(problem, ConnectionProblem::NotAUrl(_)), "{problem:?}");
    }

    #[test]
    fn the_password_has_one_place() {
        for url in ["postgres://u:hunter2@h/db", "postgres://u@h/db?password=hunter2"] {
            let problem = options(&Postgres::url(url).password("sekrit")).unwrap_err();
            assert!(matches!(problem, ConnectionProblem::PasswordTwice), "{url}: {problem:?}");
            let message = format!("{problem} {}", problem.for_commands());
            assert!(!message.contains("hunter2") && !message.contains("sekrit"), "{message}");
            assert!(options(&Postgres::url(url)).is_ok(), "{url} alone");
        }
        assert!(options(&Postgres::url("postgres://u@h/db").password("sekrit")).is_ok());
    }

    #[test]
    fn every_variable_sqlx_reads_is_refused() {
        assert_eq!(
            SQLX_VARIABLES,
            [
                "PGHOST",
                "PGPORT",
                "PGUSER",
                "PGDATABASE",
                "PGHOSTADDR",
                "PGPASSWORD",
                "PGSSLMODE",
                "PGSSLROOTCERT",
                "PGSSLCERT",
                "PGSSLKEY",
                "PGAPPNAME",
                "PGOPTIONS",
                "PGPASSFILE",
            ]
        );
        let postgres = Postgres::url("postgres://u@h/db");
        for variable in SQLX_VARIABLES {
            let problem = postgres.connect_options([OsString::from("PATH"), OsString::from(variable)]).unwrap_err();
            assert!(matches!(problem, ConnectionProblem::SqlxVariable(name) if name == *variable), "{problem:?}");
            let refusal = problem.for_commands();
            assert!(
                refusal.starts_with(&format!(
                    "{variable} is set; downbeat takes its Postgres settings only from DOWNBEAT_DATABASE_URL and \
                     DOWNBEAT_DATABASE_PASSWORD"
                )),
                "{refusal}"
            );
        }
        assert!(postgres.connect_options([OsString::from("PGFOO"), OsString::from("PG")]).is_ok());
    }

    #[test]
    fn the_password_is_always_set_as_written() {
        assert_eq!(password_in(&Postgres::url("postgres://u@h/db")), r#"password: Some("")"#);
        let written = "p@ss:w/rd%20+ é&x=1";
        assert_eq!(
            password_in(&Postgres::url("postgres://u@h/db?sslmode=disable").password(written)),
            format!("password: Some({written:?})")
        );
        assert_eq!(password_in(&Postgres::url("postgres://u:s%40cret@h/db")), r#"password: Some("s@cret")"#);
        assert_eq!(password_in(&Postgres::url("postgres://u@h/db?password=s%40cret")), r#"password: Some("s@cret")"#);
    }

    #[test]
    fn debug_shows_neither_url_nor_password() {
        let shown = format!("{:?}", Postgres::url("postgres://u:hunter2@h/db").password("sekrit"));
        assert_eq!(shown, "Postgres { .. }");
    }

    #[test]
    fn converts_from_str_string_and_string_ref() {
        let url = String::from("postgres://u@h/from");
        for postgres in [Postgres::from(url.as_str()), Postgres::from(&url), Postgres::from(url.clone())] {
            assert_eq!(options(&postgres).unwrap().get_database(), Some("from"));
        }
    }

    #[test]
    fn library_calls_get_a_database_error() {
        let problem = options(&Postgres::url("postgres://u:hunter2@h/db").password("sekrit")).unwrap_err();
        let error = crate::Error::from(problem);
        assert!(matches!(error, crate::Error::Database(_)), "{error:?}");
        assert!(error.to_string().contains("give it in one place"), "{error}");
    }

    #[test]
    fn a_refused_url_is_not_shown() {
        let problem = options(&Postgres::url("postgres://u:hunter2@h/db?sslmode=sometimes")).unwrap_err();
        assert!(matches!(problem, ConnectionProblem::Options(_)), "{problem:?}");
        let message = format!("{problem} {}", problem.for_commands());
        assert!(!message.contains("hunter2"), "{message}");
    }

    #[test]
    fn unencrypted_remote_host_follows_socket_and_hostaddr_precedence() {
        let check = |url: &str| {
            let opts = options(&Postgres::url(url)).unwrap();
            super::unencrypted_remote_host(url, &opts)
        };
        for safe in [
            "postgres://u@127.0.0.1/db",
            "postgres://u@localhost/db",
            "postgres://u@[::1]/db",
            "postgres://u@db.internal/db?host=/var/run/postgresql",
            "postgres://u@localhost/db?hostaddr=127.0.0.1",
            "postgres://u@db.internal/db?sslmode=require",
            "postgres://u@db.internal/db?sslmode=verify-full",
        ] {
            assert_eq!(check(safe), None, "{safe}");
        }
        assert_eq!(check("postgres://u@db.internal/db").as_deref(), Some("db.internal"));
        assert_eq!(check("postgres://u@localhost/db?hostaddr=10.0.0.5").as_deref(), Some("10.0.0.5"));
    }
}
