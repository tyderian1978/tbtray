//! Managing whether `tbtray-daemon.service` is enabled to start automatically
//! at login, via the systemd `--user` unit installed by `install.sh`/packaging
//! (see `systemd/tbtray-daemon.service`, `WantedBy=graphical-session.target`).
//!
//! Deliberately not exposed under Flatpak (see `sandbox.rs`) -- that build
//! installs no such unit, and Flatpak's own autostart mechanism is the
//! xdg-desktop-portal Background portal, a separate, not-yet-implemented
//! concern.
//!
//! There's no persisted `config.rs` field for this, unlike the tray's other
//! checkboxes: systemd's own enabled/disabled symlink state is the single
//! source of truth, and `install.sh` itself tells users to run `systemctl
//! --user enable` by hand, so a cached boolean here could silently drift from
//! reality. The tray checkbox queries live state instead, every time the menu
//! is opened.

use anyhow::{bail, Context, Result};
use std::process::Command;

const UNIT_NAME: &str = "tbtray-daemon.service";

/// Best-effort: any failure to even run `systemctl` (missing binary, no
/// systemd user session) is treated as "not enabled" rather than propagated,
/// since this is just read for a menu checkmark.
pub fn is_enabled() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", UNIT_NAME])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let verb = if enabled { "enable" } else { "disable" };
    let status = Command::new("systemctl")
        .args(["--user", verb, UNIT_NAME])
        .status()
        .with_context(|| format!("failed to run `systemctl --user {verb} {UNIT_NAME}`"))?;
    if !status.success() {
        bail!("`systemctl --user {verb} {UNIT_NAME}` exited with {status}");
    }
    Ok(())
}
