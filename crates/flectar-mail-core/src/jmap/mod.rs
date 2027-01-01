//! Standards-based JMAP transport.
//!
//! The wire implementation is provided by Stalwart Labs' `jmap-client`, which
//! implements RFC 8620 (Core), RFC 8621 (Mail and Submission), RFC 8887
//! (WebSocket), and EventSource push. This module owns Flectar's discovery,
//! capability policy, durable state-token integration, local projections, and
//! pending-action semantics.

pub(crate) mod calendars;
pub mod client;
pub(crate) mod contacts;
pub(crate) mod css_colors;
pub(crate) mod held;
pub(crate) mod methods;
pub(crate) mod others;
pub(crate) mod push;
pub(crate) mod refused;
pub(crate) mod shares;
pub(crate) mod sieve;
pub mod sync;
pub(crate) mod vacation;
