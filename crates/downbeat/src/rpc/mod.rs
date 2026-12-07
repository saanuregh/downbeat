//! The server's API for programs: JSON-RPC 2.0 on `POST /rpc`, with one method for each
//! operation, authenticated by a bearer key that `DOWNBEAT_API_KEYS` lists.
//!
//! A call is one [`Request`], written as the JSON-RPC `method` and `params`; its result is the
//! operation's answer, or a [`Preview`](types::Preview) when a changing method is sent with
//! `preview: true`. [`Client`] calls a server from Rust; [`types`] holds what the methods take
//! and answer.

pub(crate) mod api_keys;
pub(crate) mod server;

pub use downbeat_client::{Client, ClientStart, Code, Error, Request, TaskDeclaration, types};

/// The key `DOWNBEAT_LOCAL` trusts for every RPC call. Anyone who can reach the server knows it, so it
/// is safe only on a loopback address, where `DOWNBEAT_LOCAL` listens.
pub const LOCAL_DEVELOPMENT_KEY: &str = "downbeat_local_development_key";
