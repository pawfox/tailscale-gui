//! A small, dependency-light async client for tailscaled's LocalAPI.
//!
//! The LocalAPI is the HTTP-over-unix-socket interface the `tailscale` CLI
//! itself uses. Read-only endpoints are open to every local user; anything
//! that changes state requires root or the configured operator user.

mod client;
mod error;
pub mod types;
mod watch;

pub use client::{Client, PrefsEdit, ReqBody, default_socket_path, empty_body, escape_segment, full_body};
pub use error::{Error, Result};
pub use types::*;
pub use watch::IpnBusWatcher;
