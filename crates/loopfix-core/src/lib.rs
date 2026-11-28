//! LOOPFIX core: provider-independent loop detection, progress evaluation and
//! bounded intervention policy for AI coding agents.
//!
//! Pipeline: adapter (raw payload -> [`event::Event`]) -> [`engine::Engine`]
//! (bounded [`state::SessionState`], progress ledger, [`detect`] detectors,
//! policy/circuit breaker) -> [`policy::Action`]s -> adapter renders a response.

pub mod adapters;
pub mod detect;
pub mod engine;
pub mod event;
pub mod install;
pub mod policy;
pub mod recovery;
pub mod replay;
pub mod report;
pub mod state;
pub mod store;
pub mod text;
pub mod transcript;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
