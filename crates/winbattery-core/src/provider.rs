use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::bios::BiosInventory;
use crate::charge::{ChargeMode, ChargeState};
use crate::health::HealthTelemetry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub provider: String,
    pub supports_inhibit: bool,
    pub supports_auto: bool,
    /// True when the provider has observed that writes only work on AC.
    pub requires_ac: bool,
    pub quirks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportState {
    #[default]
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ChargeSupport {
    pub state: SupportState,
    pub reported_at_ms: u64,
}

/// The firmware boundary. Implementations are not required to be `Send`:
/// COM objects must stay on the thread that created them.
pub trait ChargeControl {
    fn probe(&mut self) -> Result<Capabilities, ProviderError>;
    fn read(&mut self) -> Result<ChargeState, ProviderError>;
    /// Read optional health evidence without changing charge-control availability or errors.
    fn read_health(&mut self) -> Option<HealthTelemetry> {
        None
    }
    /// Submit a mode; the serialized service independently verifies read-back.
    fn write_mode(&mut self, mode: ChargeMode) -> Result<(), ProviderError>;
    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError>;
    fn authenticate_bios(
        &mut self,
        _password: crate::ipc::BiosPassword,
    ) -> Result<(), BiosWriteError> {
        Err(BiosWriteError::NotSubmitted(ProviderError::Unavailable(
            "BIOS authentication is not supported by this provider".into(),
        )))
    }
    fn write_bios_setting(
        &mut self,
        _id: &str,
        _expected_current: &str,
        _value: &str,
    ) -> Result<(), BiosWriteError> {
        Err(BiosWriteError::NotSubmitted(ProviderError::Unavailable(
            "BIOS editing is not supported by this provider".into(),
        )))
    }
}

#[derive(Debug, Error)]
pub enum BiosWriteError {
    #[error("BIOS write was not submitted: {0}")]
    NotSubmitted(#[source] ProviderError),
    #[error("BIOS write was submitted; its outcome may be unknown: {0}")]
    Submitted(#[source] ProviderError),
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("device is not supported by WinBattery: {0}")]
    Unsupported(String),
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
