//! HTTP handlers mounted by [`crate::server::AgentServer::configure`].

pub(crate) mod agents;
pub(crate) mod events;
pub(crate) mod health;
#[cfg(feature = "openapi")]
pub(crate) mod openapi;
pub(crate) mod runs;
