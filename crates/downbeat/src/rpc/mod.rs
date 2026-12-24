//! The server's API for programs: JSON-RPC 2.0 on `POST /rpc`, with one method for each
//! operation, authenticated by a bearer key that `DOWNBEAT_API_KEYS` lists.
//!
//! A call is one method, written as the JSON-RPC `method` and `params`; its result is the
//! operation's answer, or a [`Preview`](types::Preview) when a changing method is sent with
//! `preview: true`. [`Client`] calls a server from Rust: [`Client::call`] with a struct in
//! [`methods`] answers the method's type, [`Client::preview`] asks a [`Previewable`] method what
//! it would do, and a [`Request`] carries a method chosen at run time. [`types`] holds what the
//! methods take and answer.

#![cfg_attr(not(feature = "client"), allow(rustdoc::broken_intra_doc_links))]

pub(crate) mod api_keys;
pub(crate) mod server;

#[cfg(feature = "client")]
pub use downbeat_client::{Client, ClientStart, Error};
pub use downbeat_client::{Code, Method, Previewable, Request, TaskDeclaration, methods, types};

/// The key `DOWNBEAT_LOCAL` trusts for every RPC call. Anyone who can reach the server knows it, so it
/// is safe only on a loopback address, where `DOWNBEAT_LOCAL` listens.
pub const LOCAL_DEVELOPMENT_KEY: &str = "downbeat_local_development_key";
