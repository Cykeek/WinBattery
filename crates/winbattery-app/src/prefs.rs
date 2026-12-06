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

#[derive(Debug, Default, Serialize, Deserialize)]
struct AppPrefs {
    #[serde(default)]
    exit_behavior: ExitBehavior,
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("WinBattery").join("app.json"))
}

pub fn load_exit_behavior() -> ExitBehavior {
    let Some(path) = path() else {
        crate::log::warn(
            "app.prefs_unavailable",
            "LOCALAPPDATA is not set; using default exit behaviour",
        );
        return ExitBehavior::default();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ExitBehavior::default();
        }
        Err(error) => {
            crate::log::warn(
                "app.prefs_read_failed",
                format!("could not read app preferences ({error}); using default exit behaviour"),
            );
            return ExitBehavior::default();
        }
    };
    match serde_json::from_str::<AppPrefs>(&text) {
        Ok(prefs) => prefs.exit_behavior,
        Err(error) => {
            crate::log::warn(
                "app.prefs_parse_failed",
                format!("app preferences did not parse ({error}); using default exit behaviour"),
            );
            ExitBehavior::default()
        }
    }
}

pub fn save_exit_behavior(behavior: ExitBehavior) -> bool {
    let Some(path) = path() else {
        crate::log::warn(
            "app.prefs_save_failed",
            "LOCALAPPDATA is not set; exit behaviour not saved",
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
    let prefs = AppPrefs {
        exit_behavior: behavior,
    };
    let Ok(text) = serde_json::to_string_pretty(&prefs) else {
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
