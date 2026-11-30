use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::bios::BiosInventory;
use crate::charge::{ChargeMode, ChargeState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub provider: String,
    pub supports_inhibit: bool,
    pub supports_auto: bool,
    /// True when the provider has observed that writes only work on AC.
    pub requires_ac: bool,
    pub quirks: Vec<String>,
}

/// The firmware boundary. Implementations are not required to be `Send`:
/// COM objects must stay on the thread that created them.
pub trait ChargeControl {
    fn probe(&mut self) -> Result<Capabilities, ProviderError>;
    fn read(&mut self) -> Result<ChargeState, ProviderError>;
    /// Ask the firmware for `mode` and report the mode it is actually in
    /// afterwards. A firmware that acknowledges but does not change is
    /// reported as a mismatch by the caller, not as an error here — the
    /// conflict tracker needs to see it to latch into `Degraded`.
    fn write_mode(&mut self, mode: ChargeMode) -> Result<ChargeMode, ProviderError>;
    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError>;
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("firmware provider is unavailable: {0}")]
    Unavailable(String),
    #[error("firmware read failed: {0}")]
    Read(String),
    #[error("firmware write failed: {0}")]
    Write(String),
    #[error("firmware inventory failed: {0}")]
    Inventory(String),
    #[error("unexpected firmware reply: {0}")]
    Protocol(String),
}
