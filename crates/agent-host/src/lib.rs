//! The agent host: it starts agents, passes ACP v2 messages between them and the interface,
//! and writes every message to a journal. Circus Core runs it as its child.

pub mod acp;
mod acp_v1;
mod agent_process;
pub mod agents;
mod asides;
pub mod clowns;
pub mod codemode;
pub mod connection;
pub mod context;
pub mod convert;
mod entries;
pub mod extensions;
pub mod history;
pub mod installs;
pub mod journal;
mod json_line;
pub mod keeper;
pub mod later;
pub mod list;
pub mod mcp;
pub mod memory;
pub mod name;
mod options;
mod outbox;
pub mod pi;
pub mod platform;
pub mod process;
pub mod profiles;
mod program;
pub mod programs;
pub mod providers;
pub mod registered;
pub mod routines;
mod safe_file;
pub mod schema;
pub mod server;
mod spool;
mod stored;
pub mod summaries;
pub mod tasks;
mod terminal;
mod waiting;
pub mod work;

pub use program::main;
pub use terminal::CORE_WRITES;
