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
        return ExitBehavior::default();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return ExitBehavior::default();
    };
    serde_json::from_str::<AppPrefs>(&text)
        .map(|prefs| prefs.exit_behavior)
        .unwrap_or_default()
}

pub fn save_exit_behavior(behavior: ExitBehavior) {
    let Some(path) = path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let prefs = AppPrefs {
        exit_behavior: behavior,
    };
    if let Ok(text) = serde_json::to_string_pretty(&prefs) {
        let _ = std::fs::write(&path, text);
    }
}
