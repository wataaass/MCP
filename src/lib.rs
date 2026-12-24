//! Local MCP proxy that condenses large tool results.
//!
//! `proxy::filter` holds the protocol logic and does no I/O; `proxy::wrap` is the stdio front end.

pub mod digest;
pub mod json;
pub mod path;
pub mod proxy;
pub mod read_result;
pub mod store;
pub mod table;
pub mod tokens;
