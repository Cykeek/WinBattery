//! The app's own preferences: a small JSON file in %LOCALAPPDATA%, separate
//! from the service settings in %ProgramData% because the service never reads it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What the title-bar close button does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitBehavior {
    /// Hide the window and stay in the notification area.
    #[default]
    Tray,
    /// Close the window and end the process; the service keeps running.
    Exit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum UiScale {
    #[default]
    Percent100,
    Percent125,
    Percent150,
    Percent175,
    Percent200,
}

impl UiScale {
    pub const ALL: [Self; 5] = [
        Self::Percent100,
        Self::Percent125,
        Self::Percent150,
        Self::Percent175,
        Self::Percent200,
    ];

    pub fn percent(self) -> u16 {
        match self {
            Self::Percent100 => 100,
            Self::Percent125 => 125,
            Self::Percent150 => 150,
            Self::Percent175 => 175,
            Self::Percent200 => 200,
        }
    }
}

impl TryFrom<u16> for UiScale {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|scale| scale.percent() == value)
            .ok_or("unsupported interface scale")
    }
}

impl From<UiScale> for u16 {
    fn from(value: UiScale) -> Self {
        value.percent()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AppPrefs {
    #[serde(default)]
    pub exit_behavior: ExitBehavior,
    #[serde(default)]
    pub ui_scale: UiScale,
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("WinBattery").join("app.json"))
}

pub fn load() -> AppPrefs {
    let Some(path) = path() else {
        crate::log::warn(
            "app.prefs_unavailable",
            "LOCALAPPDATA is not set; using default app preferences",
        );
        return AppPrefs::default();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AppPrefs::default();
        }
        Err(error) => {
            crate::log::warn(
                "app.prefs_read_failed",
                format!("could not read app preferences ({error}); using defaults"),
            );
            return AppPrefs::default();
        }
    };
    match serde_json::from_str::<AppPrefs>(&text) {
        Ok(prefs) => prefs,
        Err(error) => {
            crate::log::warn(
                "app.prefs_parse_failed",
                format!("app preferences did not parse ({error}); using defaults"),
            );
            AppPrefs::default()
        }
    }
}

pub fn save(prefs: &AppPrefs) -> bool {
    let Some(path) = path() else {
        crate::log::warn(
            "app.prefs_save_failed",
            "LOCALAPPDATA is not set; app preferences not saved",
        );
        return false;
    };
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        crate::log::warn(
            "app.prefs_save_failed",
            format!("could not create preferences directory ({error})"),
        );
        return false;
    }
    let Ok(text) = serde_json::to_string_pretty(prefs) else {
        crate::log::warn("app.prefs_save_failed", "app preferences did not serialize");
        return false;
    };
    match std::fs::write(&path, text) {
        Ok(()) => true,
        Err(error) => {
            crate::log::warn(
                "app.prefs_save_failed",
                format!("could not write app preferences ({error})"),
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_preferences_default_to_physical_pixel_scale() {
        let prefs: AppPrefs = serde_json::from_str(r#"{"exit_behavior":"exit"}"#).unwrap();
        let value = serde_json::to_value(prefs).unwrap();
        assert_eq!(value["exit_behavior"], "exit");
        assert_eq!(value["ui_scale"], 100);
    }

    #[test]
    fn all_five_scales_round_trip_without_losing_exit_behavior() {
        for percent in [100, 125, 150, 175, 200] {
            let text = format!(r#"{{"exit_behavior":"exit","ui_scale":{percent}}}"#);
            let prefs: AppPrefs = serde_json::from_str(&text).unwrap();
            let value = serde_json::to_value(prefs).unwrap();
            assert_eq!(value["exit_behavior"], "exit");
            assert_eq!(value["ui_scale"], percent);
        }
    }

    #[test]
    fn invalid_scales_are_rejected_at_the_storage_boundary() {
        for invalid in [
            "0", "99", "101", "201", "65535", "-1", "125.5", "null", "\"150\"",
        ] {
            let text = format!(r#"{{"exit_behavior":"exit","ui_scale":{invalid}}}"#);
            assert!(
                serde_json::from_str::<AppPrefs>(&text).is_err(),
                "{invalid}"
            );
        }
    }
}
