//! User-toggleable settings, exposed via the tray's "Settings" submenu and
//! persisted to disk so they survive a daemon restart.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Launch Thunderbird as soon as the daemon starts, instead of waiting for
    /// the user to click the tray icon.
    #[serde(default)]
    pub start_thunderbird_on_launch: bool,
    /// Whenever tbtray itself exits -- via its own "Quit" menu item, or an
    /// external stop (systemd, logout, SIGTERM) -- also quit Thunderbird
    /// rather than leaving it running with no tray to manage it. Defaults on,
    /// since that matches the tray's "Quit" item having always been meant as
    /// a full teardown; uncheck it to let Thunderbird outlive the tray.
    #[serde(default = "default_true")]
    pub quit_thunderbird_on_exit: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            start_thunderbird_on_launch: false,
            quit_thunderbird_on_exit: true,
        }
    }
}

pub fn config_path() -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    dir.join("tbtray").join("config.json")
}

/// Falls back to `Config::default()` if the file is missing or unreadable --
/// there's no first-run setup step, just sensible defaults.
pub fn load() -> Config {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Best-effort save; a failure here (e.g. a read-only home) shouldn't crash the
/// daemon over a settings toggle, just leave the on-disk value stale.
pub fn save(config: &Config) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            log::warn!("tbtray-daemon: failed to create config dir: {e}");
            return;
        }
    }
    match serde_json::to_string_pretty(config) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                log::warn!(
                    "tbtray-daemon: failed to write config to {}: {e}",
                    path.display()
                );
            }
        }
        Err(e) => log::warn!("tbtray-daemon: failed to serialize config: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_expectations() {
        let config = Config::default();
        assert!(!config.start_thunderbird_on_launch);
        assert!(config.quit_thunderbird_on_exit);
    }

    #[test]
    fn round_trips_through_json() {
        let config = Config {
            start_thunderbird_on_launch: true,
            quit_thunderbird_on_exit: false,
        };
        let json = serde_json::to_string(&config).unwrap();
        let decoded: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(config, decoded);
    }

    #[test]
    fn ignores_settings_from_older_versions() {
        let decoded: Config = serde_json::from_str(r#"{"debug_window_enabled": true}"#).unwrap();
        assert_eq!(decoded, Config::default());
    }

    #[test]
    fn missing_fields_fall_back_to_default() {
        // Forward-compat: an older config file (or a hand-edited partial one)
        // shouldn't fail to load just because a field was added later.
        let decoded: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(decoded, Config::default());
    }
}
