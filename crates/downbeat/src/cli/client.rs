//! What `start` and `backfill` share: the server they call and the key they call it with, reading an
//! input, and printing a preview.

use serde_json::Value;

use crate::env;
use crate::process_error::ProcessError;
use crate::rpc::Client;
use crate::rpc::types::Preview;

/// A client of the server the environment names.
pub(super) fn client() -> Result<Client, ProcessError> {
    let server_url = env::text(env::SERVER_URL).map_err(ProcessError::Refused)?;
    let local = env::switch(env::LOCAL).map_err(ProcessError::Refused)?;
    let (url, key) = server_and_key(server_url, local, std::env::var(env::API_KEY))?;
    Ok(Client::new(&url, key))
}

/// The value of `--input`.
pub(super) fn input(text: Option<&str>) -> Result<Option<Value>, ProcessError> {
    text.map(serde_json::from_str).transpose().map_err(|source| ProcessError::NotJson { what: "--input", source })
}

pub(super) fn print(preview: &Preview) {
    for effect in &preview.effects {
        println!("{effect}");
    }
    for condition in &preview.false_conditions {
        println!("false now: {condition}");
    }
    eprintln!("This was a preview: nothing was started.");
}

/// The server to call and the key to call it with. The key is a secret, so it comes only from
/// the environment and is never shown.
fn server_and_key(
    server_url: Option<String>,
    local: bool,
    api_key: Result<String, std::env::VarError>,
) -> Result<(String, String), ProcessError> {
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

fn is_loopback_url(text: &str) -> bool {
    let Ok(url) = url::Url::parse(text) else { return false };
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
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
