mod archive;
mod blocks;
mod commands;
mod config;
// `DevContractEvent`, `get_contract`, `list_contracts` and `list_events` are only called by
// tests so far. The contract that gives them a caller removes the attribute.
#[allow(dead_code)]
mod contracts;
mod fs_guard;
mod git_exclude;
mod materialize;
mod orchestrator;
mod render;
mod scan;
// `REASON_ARCHITECT_WRITE_VIOLATION`, `architect_violations` and `restore_files`
// are only called by tests or the T9 restore command so far.
#[allow(dead_code)]
mod snapshot;
mod store;
mod templates;

#[cfg(test)]
mod tests;

pub use commands::*;
pub use contracts::{is_project_busy, recover};
pub use orchestrator::tick;
pub(crate) use store::{dev_session_project_id, ensure_dev_session_open, verify_dev_session};
