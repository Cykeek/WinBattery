pub mod hp;

pub use hp::HpProvider;

use winbattery_core::bios::BiosInventory;
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::health::HealthTelemetry;
use winbattery_core::provider::{BiosWriteError, Capabilities, ChargeControl, ProviderError};

pub enum Provider {
    Hp(Box<HpProvider>),
    Unsupported(String),
    Unavailable(String),
}

impl Provider {
    pub fn detect() -> Self {
        match HpProvider::new() {
            Ok(provider) => Self::Hp(Box::new(provider)),
            Err(error) => {
                crate::log::warn(
                    "provider.detection_failed",
                    format!("no verified charge-control provider: {error}"),
                );
                match error {
                    ProviderError::Unsupported(reason) => Self::Unsupported(reason),
                    error => Self::Unavailable(error.to_string()),
                }
            }
        }
    }
}

impl ChargeControl for Provider {
    fn probe(&mut self) -> Result<Capabilities, ProviderError> {
        match self {
            Self::Hp(provider) => provider.probe(),
            Self::Unsupported(reason) => Err(ProviderError::Unsupported(reason.clone())),
            Self::Unavailable(reason) => Err(ProviderError::Unavailable(reason.clone())),
        }
    }

    fn read(&mut self) -> Result<ChargeState, ProviderError> {
        match self {
            Self::Hp(provider) => provider.read(),
            Self::Unsupported(reason) | Self::Unavailable(reason) => {
                Err(ProviderError::Unavailable(reason.clone()))
            }
        }
    }

    fn write_mode(&mut self, mode: ChargeMode) -> Result<(), ProviderError> {
        match self {
            Self::Hp(provider) => provider.write_mode(mode),
            Self::Unsupported(reason) | Self::Unavailable(reason) => {
                Err(ProviderError::Unavailable(reason.clone()))
            }
        }
    }

    fn read_health(&mut self) -> Option<HealthTelemetry> {
        match self {
            Self::Hp(provider) => provider.read_health(),
            Self::Unsupported(_) | Self::Unavailable(_) => None,
        }
    }

    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError> {
        match self {
            Self::Hp(provider) => provider.read_inventory(),
            Self::Unsupported(reason) | Self::Unavailable(reason) => {
                Err(ProviderError::Unavailable(reason.clone()))
            }
        }
    }

    fn authenticate_bios(
        &mut self,
        password: winbattery_core::ipc::BiosPassword,
    ) -> Result<(), BiosWriteError> {
        match self {
            Self::Hp(provider) => provider.authenticate_bios(password),
            _ => Err(BiosWriteError::NotSubmitted(ProviderError::Unavailable(
                "BIOS interface unavailable".into(),
            ))),
        }
    }

    fn write_bios_setting(
        &mut self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> Result<(), BiosWriteError> {
        match self {
            Self::Hp(provider) => provider.write_bios_setting(id, expected_current, value),
            Self::Unsupported(reason) | Self::Unavailable(reason) => Err(
                BiosWriteError::NotSubmitted(ProviderError::Unavailable(reason.clone())),
            ),
        }
    }
}
