use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! catalog {
    ($($name:ident = $text:literal),+ $(,)?) => {
        /// Stable cause identifiers; never recycle an assigned value.
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
        pub enum DiagnosticCode {
            $(#[serde(rename = $text)] $name,)+
            #[serde(rename = "0xF01", other)]
            Internal,
        }

        impl DiagnosticCode {
            pub const ALL: &'static [Self] = &[$(Self::$name,)+ Self::Internal];
        }

        impl fmt::Display for DiagnosticCode {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self {
                    $(Self::$name => $text,)+
                    Self::Internal => "0xF01",
                })
            }
        }
    };
}

catalog! {
    ServiceImage = "0x101",
    ServiceRegistration = "0x102",
    ServiceStart = "0x103",
    ServiceRestart = "0x104",
    PipeUnavailable = "0x201",
    RequestTimeout = "0x202",
    UntrustedServer = "0x203",
    ServerIdentity = "0x204",
    ConnectionLost = "0x205",
    RequestDeadline = "0x206",
    WorkerBusy = "0x207",
    WorkerUnavailable = "0x208",
    WorkerTimeout = "0x209",
    WorkerDropped = "0x20A",
    ProtocolMismatch = "0x301",
    InvalidResponse = "0x302",
    MissingStatus = "0x303",
    MissingMutation = "0x304",
    InvalidRequest = "0x305",
    ProviderUnavailable = "0x401",
    FirmwareRead = "0x402",
    AcRequired = "0x403",
    FirmwareProtocol = "0x404",
    StaleTelemetry = "0x405",
    SettingsSave = "0x501",
    WriteUncertain = "0x502",
    ReadBackUnavailable = "0x503",
    PolicyBlocked = "0x504",
    StateChanged = "0x505",
    InvalidLimit = "0x506",
    OutcomeUnknown = "0x507",
    WriteMismatch = "0x601",
    BiosOverride = "0x602",
    BiosInventory = "0x701",
    BiosEditRejected = "0x702",
    BiosWriteUncertain = "0x703",
    BiosReadBackUnavailable = "0x704",
    BiosReadBackMismatch = "0x705",
    HistoryModified = "0x801",
    HistoryUnreadable = "0x802",
    DiagnosticsExport = "0x901",
}

impl std::error::Error for DiagnosticCode {}

/// A classified failure with the original diagnostic context retained.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct DiagnosticError {
    pub code: DiagnosticCode,
    pub message: String,
}

impl DiagnosticError {
    pub fn new(code: DiagnosticCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
