//! Shared domain types and policy for WinBattery.
//!
//! This crate is deliberately free of Windows dependencies so the charge band,
//! BIOS classification, and conflict state machine can be tested on any host.

pub mod appusage;
pub mod band;
pub mod bios;
pub mod charge;
pub mod charging;
pub mod classify;
pub mod conflict;
pub mod devlog;
pub mod diagnostics;
pub mod energy;
pub mod error_codes;
pub mod health;
pub mod history;
pub mod ipc;
pub mod policy;
pub mod provider;
pub mod rate;
pub mod seal;
pub mod ticker;

/// Current wall-clock time as Unix milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
