//! `start`: checks the task name and that `--input` is valid JSON locally, then calls `tasks.start`
//! on the server, which validates the input against its deployed schema.

use std::process::ExitCode;

use clap::Args;

use crate::definition::Definition;
use crate::process_error::ProcessError;

#[derive(Debug, Args)]
pub(super) struct StartArgs {
    /// The task's name; `tasks` lists them.
    task: Option<String>,
    /// The input, as JSON. Default `null`.
    #[arg(long)]
    input: Option<String>,
    /// The date the run is for (YYYY-MM-DD); default the task's latest date.
    #[arg(long)]
    for_date: Option<jiff::civil::Date>,
    /// Run even when the task's conditions are false.
    #[arg(long)]
    ignore_conditions: bool,
    /// Print what the start would do, and the conditions that are false now; start nothing.
    #[arg(long)]
    preview: bool,
}

#[cfg(feature = "client")]
pub(super) async fn run<S>(args: StartArgs, definition: Definition<S>, binary: &str) -> Result<ExitCode, ProcessError> {
    use crate::env;
    use crate::registry::Registry;
    use crate::rpc::types::{StartRequest, Started};
    use crate::rpc::{Client, methods};

    let registry = Registry::build_or_explain(definition)?;
    let name = match super::task_named(&registry, args.task.as_deref(), binary) {
        Ok(task) => task.spec.name.to_owned(),
        Err(code) => return Ok(code),
    };
    let input = match &args.input {
        Some(text) => serde_json::from_str(text).map_err(|source| ProcessError::NotJson { what: "--input", source })?,
        None => serde_json::Value::Null,
    };
    let mut request = StartRequest::new(input);
    if let Some(date) = args.for_date {
        request = request.for_date(date);
    }
    if args.ignore_conditions {
        request = request.ignore_conditions();
    }
    let server_url = env::text(env::SERVER_URL).map_err(ProcessError::Refused)?;
    let local = env::switch(env::LOCAL).map_err(ProcessError::Refused)?;
    let (url, key) = server_and_key(server_url, local, std::env::var(env::API_KEY))?;
    let client = Client::new(&url, key);
    let start = methods::TasksStart { name, request, idempotency_key: None };
    if args.preview {
        let preview = client.preview(start).await?;
        for effect in &preview.effects {
            println!("{effect}");
        }
        for condition in &preview.false_conditions {
            println!("false now: {condition}");
        }
        eprintln!("This was a preview: nothing was started.");
        return Ok(ExitCode::SUCCESS);
    }
    let started = client.call(start).await?;
    println!(
        "{}",
        match started {
            Started::New(id) => format!("created run {id}"),
            Started::Joined(id) => format!("joined run {id}, already queued for the same work"),
            Started::Repeated(id) => format!("repeated run {id}, made by an earlier start with the same key"),
            Started::Unknown(id) => format!("started run {id}"),
        }
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "client"))]
#[expect(clippy::unused_async, reason = "matches the client-enabled signature")]
pub(super) async fn run<S>(
    _args: StartArgs,
    _definition: Definition<S>,
    _binary: &str,
) -> Result<ExitCode, ProcessError> {
    Err(ProcessError::Refused(
        "start needs downbeat's `client` Cargo feature, which this binary was built without".to_owned(),
    ))
}

/// The server `start` calls and the key it calls with. The key is a secret, so it comes only from
/// the environment and is never shown.
#[cfg(feature = "client")]
fn server_and_key(
    server_url: Option<String>,
    local: bool,
    api_key: Result<String, std::env::VarError>,
) -> Result<(String, String), ProcessError> {
    use crate::env;

    let api_key = match api_key {
        Ok(key) if !key.is_empty() => Some(key),
        Ok(_) | Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(ProcessError::Refused(format!(
                "{} is not text; set it to the key `keygen` printed",
                env::API_KEY
            )));
        }
    };
    if local {
        if api_key.is_some() {
            return Err(ProcessError::Refused(format!(
                "{} calls with the local development key, and {} gives another; set only one",
                env::LOCAL,
                env::API_KEY
            )));
        }
        if let Some(url) = &server_url
            && !is_loopback_url(url)
        {
            return Err(ProcessError::Refused(format!(
                "{} is for a server on this machine; unset it to call another {}",
                env::LOCAL,
                env::SERVER_URL
            )));
        }
        let url = server_url.unwrap_or_else(|| format!("http://{}", crate::server::http::LOCAL_LISTEN));
        return Ok((url, crate::rpc::LOCAL_DEVELOPMENT_KEY.to_owned()));
    }
    let url = server_url.ok_or_else(|| {
        ProcessError::Refused(format!(
            "say which server to call with {}, or set {}=true for a server started with it",
            env::SERVER_URL,
            env::LOCAL
        ))
    })?;
    let key = api_key.ok_or_else(|| {
        ProcessError::Refused(format!(
            "set {} to a key the server trusts, as `keygen` prints it; it is read only from the environment",
            env::API_KEY
        ))
    })?;
    Ok((url, key))
}

#[cfg(feature = "client")]
fn is_loopback_url(text: &str) -> bool {
    let Ok(url) = url::Url::parse(text) else { return false };
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(all(test, feature = "client"))]
mod tests {
    use std::env::VarError;

    use super::server_and_key;

    #[test]
    fn local_mode_refuses_an_api_key_or_a_non_loopback_server_url() {
        let (url, key) = server_and_key(None, true, Err(VarError::NotPresent)).unwrap();
        assert_eq!(url, format!("http://{}", crate::server::http::LOCAL_LISTEN));
        assert_eq!(key, crate::rpc::LOCAL_DEVELOPMENT_KEY);

        let (url, key) = server_and_key(Some("http://127.0.0.1:9999".into()), true, Ok(String::new())).unwrap();
        assert_eq!(url, "http://127.0.0.1:9999");
        assert_eq!(key, crate::rpc::LOCAL_DEVELOPMENT_KEY);

        let (url, _) = server_and_key(Some("http://[::1]:9999".into()), true, Err(VarError::NotPresent)).unwrap();
        assert_eq!(url, "http://[::1]:9999");

        let conflict = server_and_key(Some("https://prod.example.com".into()), true, Ok("secret-key".into()))
            .unwrap_err()
            .to_string();
        assert!(conflict.contains("DOWNBEAT_LOCAL") && conflict.contains("DOWNBEAT_API_KEY"), "{conflict}");
        assert!(!conflict.contains("secret-key"), "never echo the key: {conflict}");

        let remote = server_and_key(Some("https://prod.example.com".into()), true, Err(VarError::NotPresent))
            .unwrap_err()
            .to_string();
        assert!(remote.contains("DOWNBEAT_LOCAL") && remote.contains("DOWNBEAT_SERVER_URL"), "{remote}");

        let (url, key) = server_and_key(Some("https://prod.example.com".into()), false, Ok("real-key".into())).unwrap();
        assert_eq!((url.as_str(), key.as_str()), ("https://prod.example.com", "real-key"));
    }
}
