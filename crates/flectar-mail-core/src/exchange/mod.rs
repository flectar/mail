//! Exchange Web Services (EWS) transport.
//!
//! EWS speaks SOAP over HTTPS. Thunderbird's `ews` crate provides the typed
//! operations and their XML; this module provides the signed-in HTTP session
//! (NTLM over HTTPS, cookies kept for the session) and the request/response
//! plumbing. The sync layer calls typed operations through [`client::EwsClient`].

pub(crate) mod actions;
pub(crate) mod autodiscover;
pub(crate) mod calendar;
pub mod client;
pub(crate) mod folders;
pub(crate) mod messages;
pub(crate) mod send;
