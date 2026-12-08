//! OpenClaude engine core, ported from the Node/TS implementation (`lib/*.ts`).
//! Parity is enforced by tests ported from `scripts/check-*.ts` / `scripts/check-jail.mjs`
//! (see docs/rust-desktop-plan.md).

pub mod config;
pub mod jail;
pub mod policy;

/// Serializes tests that mutate process-global state (OPENCLAUDE_DATA) so the
/// ported config/jail scripts never race each other. Individual unit tests that
/// only touch thread-local workspace state do not need it.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Mutex, MutexGuard};

    pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }
}
