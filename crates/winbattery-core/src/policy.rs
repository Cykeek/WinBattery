use serde::{Deserialize, Serialize};

use crate::bios::BiosFeature;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BiosPolicy {
    #[default]
    Automatic,

    Always,

    MonitorOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveMode {
    Enforce,
    Monitor,
}

impl EffectiveMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Monitor => "monitor",
        }
    }
}

pub fn effective_mode(policy: BiosPolicy, _features: &[BiosFeature]) -> EffectiveMode {
    match policy {
        BiosPolicy::MonitorOnly => EffectiveMode::Monitor,
        BiosPolicy::Automatic | BiosPolicy::Always => EffectiveMode::Enforce,
    }
}

#[cfg(test)]
#[path = "tests/policy.rs"]
mod tests;
