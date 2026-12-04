//! The server's API for programs: JSON-RPC 2.0 on `POST /rpc`, with one method for each
//! operation, authenticated by a bearer key that `DOWNBEAT_API_KEYS` lists.
//!
//! A call is one [`Request`], written as the JSON-RPC `method` and `params`; its result is the
//! operation's answer, or a [`Preview`](types::Preview) when a changing method is sent with
//! `preview: true`. [`Client`] calls a server from Rust; [`types`] holds what the methods take
//! and answer.

pub(crate) mod api_keys;
mod client;
mod job_declaration;
mod request;
pub(crate) mod server;
pub mod types;

pub use client::{Client, ClientStart, Error};
pub use job_declaration::JobDeclaration;
pub use request::Request;

/// The key `--local` trusts for every RPC call. Anyone who can reach the server knows it, so it
/// is safe only on a loopback address, where `--local` listens.
pub const LOCAL_DEVELOPMENT_KEY: &str = "downbeat_local_development_key";

/// What a JSON-RPC error answer's `code` says went wrong. Every error answer also has a sentence in
/// `message`, and an application error has the API's error word (such as `not_found`) in
/// `data.code`.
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
    /// -32001: the call has no key, or one the server does not trust.
    Unauthenticated,
    /// -32004: what the call names does not exist.
    NotFound,
    /// -32009: the state the call acts on does not allow it now.
    Conflict,
    /// -32022: a value does not fit what it is for, such as an input of the wrong type.
    BadInput,
    /// -32000: the server failed: its database, or a rule of the product.
    Failed,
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
            Code::Unauthenticated => -32001,
            Code::NotFound => -32004,
            Code::Conflict => -32009,
            Code::BadInput => -32022,
            Code::Failed => -32000,
            Code::Other(number) => number,
        }
    }

    /// The code a number stands for.
    pub fn from_number(number: i64) -> Code {
        [
            Code::ParseError,
            Code::InvalidRequest,
            Code::MethodNotFound,
            Code::InvalidParams,
            Code::Unauthenticated,
            Code::NotFound,
            Code::Conflict,
            Code::BadInput,
            Code::Failed,
        ]
        .into_iter()
        .find(|code| code.number() == number)
        .unwrap_or(Code::Other(number))
    }
}
