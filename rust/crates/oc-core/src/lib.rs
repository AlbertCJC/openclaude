//! OpenClaude engine core, ported from the Node/TS implementation (`lib/*.ts`).
//! Parity is enforced by tests ported from `scripts/check-*.ts` /
//! `scripts/check-jail.mjs` (see docs/rust-desktop-plan.md).

pub mod agent;
pub mod config;
pub mod jail;
pub mod policy;
pub mod prompt;
pub mod provider;
pub mod tools;

mod jobs;

/// Serializes tests that mutate process-global state (OPENCLAUDE_DATA) and
/// hosts the mock SSE provider; only compiled for `cargo test`.
#[cfg(test)]
pub(crate) mod test_support;

pub mod mcp;
pub mod memory;
