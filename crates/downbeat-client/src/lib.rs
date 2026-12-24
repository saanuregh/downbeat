//! A client of a downbeat server's RPC, for services that start and watch tasks without running
//! the engine: JSON-RPC 2.0 on `POST /rpc`, authenticated by a bearer key.
//!
//! A call is one method, written as the JSON-RPC `method` and `params`; its result is the
//! operation's answer, or a [`Preview`](types::Preview) when a changing method is sent with
//! `preview: true`. [`Client`] calls a server from Rust: [`Client::call`] with a struct in
//! [`methods`] answers the method's type, [`Client::preview`] asks a [`Previewable`] method what
//! it would do, and a [`Request`] carries a method chosen at run time. [`types`] holds what the
//! methods take and answer. Declare the tasks a service starts with [`declare_task!`].
//!
//! The `downbeat` crate re-exports this crate at `downbeat::rpc`, and [`declare_task!`] as
//! `downbeat::declare_task!`.
//!
//! # Features
//!
//! - `client` (on by default): the HTTP [`Client`] (depends on `reqwest`). Disable with
//!   `default-features = false` to depend only on the RPC [`Request`], [`methods`], [`types`] and
//!   [`declare_task!`].
//! - `sqlx` (off by default): lets the engine store the [`types`] words, such as
//!   [`types::RunStatus`], as Postgres text; a service does not need it.
//!
//! ```
//! # #[cfg(feature = "client")]
//! # mod client_example {
//! use downbeat_client::{Client, declare_task};
//!
//! declare_task!(pub send_report: String);
//!
//! async fn start(client: &Client) -> Result<(), downbeat_client::Error> {
//!     let started = client.start(send_report, &"2026-12-05".to_owned()).priority(5).await?;
//!     println!("{}", started.run_id());
//!     Ok(())
//! }
//! # }
//! ```

#![cfg_attr(not(feature = "client"), allow(rustdoc::broken_intra_doc_links))]

#[cfg(feature = "client")]
mod client;
mod request;
mod start_setters;
mod task_declaration;
pub mod types;

#[cfg(feature = "client")]
pub use client::{Client, ClientStart, Error};
/// The `jiff` this client's RPC types are written in. Name dates and timestamps through it, as
/// `downbeat_client::jiff::Timestamp`, so their version always matches the client's.
pub use jiff;
pub use request::{Method, Previewable, Request, methods};
pub use task_declaration::TaskDeclaration;

/// What a JSON-RPC error answer's `code` says went wrong. Every error answer also has a sentence in
/// `message`. The four standard codes refuse the call itself; [`Code::Application`] is every other
/// refusal or failure, and its word in `data.code` (an [`ErrorCode`](types::ErrorCode) such as
/// `not_found`) says which, so a caller branches on that word. Two standard codes carry a word too:
/// `bad_request` with invalid params, and `too_large` with an invalid request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Code {
    /// -32700: the body is not JSON.
    ParseError,
    /// -32600: the body is not one JSON-RPC 2.0 request with an `id`.
    InvalidRequest,
    /// -32601: there is no method of that name.
    MethodNotFound,
    /// -32602: the params do not fit the method, or the operation found the request malformed.
    InvalidParams,
    /// -32000: an application error, named by the word in `data.code`.
    Application,
    /// A code this version does not know.
    Other(i64),
}

impl Code {
    /// The number JSON-RPC writes.
    pub fn number(self) -> i64 {
        match self {
            Code::ParseError => -32700,
            Code::InvalidRequest => -32600,
            Code::MethodNotFound => -32601,
            Code::InvalidParams => -32602,
            Code::Application => -32000,
            Code::Other(number) => number,
        }
    }

    /// The code a number stands for.
    pub fn from_number(number: i64) -> Code {
        [Code::ParseError, Code::InvalidRequest, Code::MethodNotFound, Code::InvalidParams, Code::Application]
            .into_iter()
            .find(|code| code.number() == number)
            .unwrap_or(Code::Other(number))
    }
}
