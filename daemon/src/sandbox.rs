//! Detecting whether this process is itself running inside a Flatpak sandbox,
//! and reaching the real host from inside one when it is.
//!
//! Nothing else in this project is Flatpak-aware except through this module:
//! `main.rs` uses [`is_sandboxed`] to decide whether ksni can own its usual
//! D-Bus well-known name, and `thunderbird.rs` uses [`host_command`] for
//! every place it needs to find/launch/signal the *host's* Thunderbird
//! process, since a sandboxed daemon's own `/proc` and `$PATH` only reflect
//! its private mount/PID namespace, not the host's.

use std::process::Command;

/// Flatpak writes this file into every sandboxed app's mount namespace; its
/// presence is the standard, documented way an app detects it's running
/// under Flatpak (see `flatpak-info(5)`).
const FLATPAK_INFO_PATH: &str = "/.flatpak-info";

pub fn is_sandboxed() -> bool {
    std::path::Path::new(FLATPAK_INFO_PATH).exists()
}

/// A `Command` for `program` that runs on the real host even when this
/// process is itself sandboxed (via `flatpak-spawn --host`), or directly
/// otherwise. Requires the `--talk-name=org.freedesktop.Flatpak` sandbox
/// permission when sandboxed -- see flatpak/eu.tbtray.TBTray.yml.
pub fn host_command(program: &str) -> Command {
    if is_sandboxed() {
        let mut cmd = Command::new("flatpak-spawn");
        cmd.arg("--host").arg(program);
        cmd
    } else {
        Command::new(program)
    }
}
