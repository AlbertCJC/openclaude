//! OpenClaude engine core, ported from the Node/TS implementation (`lib/*.ts`).
//! Parity is enforced by tests ported from `scripts/check-*.ts` /
//! `scripts/check-jail.mjs` (see docs/rust-desktop-plan.md).

pub mod agent;
pub mod agents;
pub mod changes;
pub mod commands;
pub mod config;
pub mod context;
pub mod diff;
pub mod history;
pub mod hooks;
pub mod jail;
pub mod judge;
pub mod plugins;
pub mod policy;
pub mod prompt;
pub mod provider;
pub mod schedule;
pub mod skills;
pub mod tools;
pub mod update;

mod jobs;

/// Serializes tests that mutate process-global state (OPENCLAUDE_DATA) and
/// hosts the mock SSE provider; only compiled for `cargo test`.
#[cfg(test)]
pub(crate) mod test_support;

pub mod mcp;
pub mod memory;
