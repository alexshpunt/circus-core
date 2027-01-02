//! An agent that speaks ACP v1, such as OpenCode, as an ACP v2 agent. [`crate::acp`] runs its processes.

mod answers;
mod converter;
mod session;
mod setup;
mod tools;
mod updates;
mod wire;

pub use self::{converter::Converter, setup::initialize, wire::Wire};
