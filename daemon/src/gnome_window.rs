//! GNOME window-state bridge, a client of the companion Shell extension.
//!
//! The GNOME counterpart to `kde_window.rs` and `cosmic_window.rs`: keeps
//! `tb_visible`/`tb_focused` accurate when Thunderbird's window is minimized,
//! restored, or focused directly rather than through the tray. Requires the
//! "TbTray Window Bridge" extension (`gnome-extension/window-bridge@tbtray.eu/`);
//! without it, the tray relies on the WebExtension's own reports.
//!
//! # Direction of the D-Bus link
//!
//! The reverse of KDE. KWin scripts can't expose D-Bus methods, so there the
//! daemon hosts the service. A Shell extension can, so here the *extension*
//! hosts `eu.tbtray.WindowBridge1` and this module only makes outgoing calls.
//! The object lives on gnome-shell's own connection, so its destination is
//! `org.gnome.Shell`. That name exists on every GNOME session, which is why
//! `ping` checks for our object rather than for the bus name.
//!
//! # Threading
//!
//! With no inbound D-Bus methods, only one rule from `kde_window.rs` applies:
//! never call `zbus::blocking` from a ksni-dispatched context. All D-Bus work
//! happens on one plain bridge thread.
//!
//! # Polling rather than signals
//!
//! A D-Bus signal match on a well-known name may not follow a change of owner,
//! which is what happens when gnome-shell restarts on X11. Polling recovers by
//! itself, keeps the extension stateless, and lets a single thread handle both
//! polls and commands.
//!
//! # Mutter details worth knowing
//!
//! From Mutter's source (`src/core/window.c`, `src/core/display.c`):
//!
//! - `minimized` is a real GObject property and emits `notify::minimized`.
//! - `has-focus` is not, so `notify::has-focus` would never fire. Focus changes
//!   are announced by the display's `focus-window` property.
//! - `meta_window_activate()` is exempt from focus-stealing prevention.
//! - `meta_window_get_pid()` returns `0` for "unknown", which never matches.
//!
//! # Limitation
//!
//! Windows are matched by PID only. If a compose window is open alongside the
//! main window, whichever Mutter lists first is used.

use ksni::blocking::Handle;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;
use zbus::blocking::Connection;

use crate::tray::TbTray;

const BRIDGE_DESTINATION: &str = "org.gnome.Shell";
const BRIDGE_PATH: &str = "/eu/tbtray/WindowBridge";
const BRIDGE_INTERFACE: &str = "eu.tbtray.WindowBridge1";
/// Short enough that a stale label is rarely noticed, without polling wastefully.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Must match `PROTOCOL_VERSION` in the extension's `extension.js`. Nothing
/// enforces this across the two languages, so bump both together.
const PROTOCOL_VERSION: u32 = 1;

/// Same permissive rule as `is_definitely_not_kde` in `kde_window.rs`: only
/// rules GNOME out when a different desktop is explicitly named.
fn is_definitely_not_gnome() -> bool {
    let xdg_current_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    !xdg_current_desktop.is_empty()
        && !xdg_current_desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case("gnome"))
}

enum BridgeCommand {
    WatchPid(u32),
    StopWatching,
    SetMinimized(bool),
    Activate,
}

/// A thin handle to the bridge thread. Its methods only queue a command, so they
/// are safe to call from any context.
pub struct GnomeWindowBridge {
    commands: Sender<BridgeCommand>,
}

impl GnomeWindowBridge {
    /// Spawns the bridge thread and returns immediately. Must never block, for
    /// the same reason as `KdeWindowBridge::spawn`.
    pub fn spawn(handle: Handle<TbTray>) {
        if is_definitely_not_gnome() {
            log::info!(
                "tbtray-daemon: XDG_CURRENT_DESKTOP names a non-GNOME desktop, skipping GNOME-specific window state tracking"
            );
            return;
        }
        std::thread::spawn(move || run_bridge_thread(handle));
    }

    pub fn watch_pid(&self, pid: u32) {
        let _ = self.commands.send(BridgeCommand::WatchPid(pid));
    }

    pub fn stop_watching(&self) {
        let _ = self.commands.send(BridgeCommand::StopWatching);
    }

    pub fn set_minimized(&self, minimized: bool) {
        let _ = self.commands.send(BridgeCommand::SetMinimized(minimized));
    }

    pub fn activate(&self) {
        let _ = self.commands.send(BridgeCommand::Activate);
    }
}

/// Runs on its own plain thread for the daemon's lifetime. `recv_timeout` serves
/// both as the wait for a command and as the delay between polls.
fn run_bridge_thread(handle: Handle<TbTray>) {
    let connection = match Connection::session() {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "tbtray-daemon: couldn't connect to the session bus for GNOME window tracking: {e:#}"
            );
            return;
        }
    };

    // Diagnostic only: polling starts regardless, so an extension enabled later
    // is picked up without restarting the daemon.
    match ping(&connection) {
        Ok(v) if v == PROTOCOL_VERSION => log::info!(
            "tbtray-daemon: confirmed the TbTray Window Bridge GNOME Shell extension is present (protocol v{v}); GNOME window watcher ready"
        ),
        Ok(v) => log::warn!(
            "tbtray-daemon: TbTray Window Bridge extension present but speaks protocol v{v}, daemon expects v{PROTOCOL_VERSION} -- update the extension and/or the daemon"
        ),
        Err(e) => log::warn!(
            "tbtray-daemon: TbTray Window Bridge GNOME Shell extension not detected ({e:#}) -- install and enable it (see README) for accurate Show/Hide state on GNOME"
        ),
    }

    let (command_tx, command_rx) = mpsc::channel::<BridgeCommand>();
    // Register with the tray from here; `spawn` has already returned.
    handle.update(|tray| {
        tray.set_gnome_bridge(GnomeWindowBridge {
            commands: command_tx,
        })
    });

    let mut watched_pid: Option<u32> = None;
    let mut last_logged = None;
    loop {
        match command_rx.recv_timeout(POLL_INTERVAL) {
            Ok(BridgeCommand::WatchPid(pid)) => watched_pid = Some(pid),
            Ok(BridgeCommand::StopWatching) => watched_pid = None,
            Ok(BridgeCommand::SetMinimized(minimized)) => {
                if let Some(pid) = watched_pid {
                    if let Err(e) = set_minimized(&connection, pid, minimized) {
                        log::warn!("tbtray-daemon: GNOME SetMinimized failed: {e:#}");
                    }
                }
            }
            Ok(BridgeCommand::Activate) => {
                if let Some(pid) = watched_pid {
                    if let Err(e) = activate(&connection, pid) {
                        log::warn!("tbtray-daemon: GNOME Activate failed: {e:#}");
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break, // daemon shutting down
        }

        let Some(pid) = watched_pid else { continue };
        match get_state(&connection, pid) {
            Ok((true, minimized, focused)) => {
                // Only on change: logging every poll would fill the debug log.
                if last_logged != Some((minimized, focused)) {
                    last_logged = Some((minimized, focused));
                    log::info!(
                        "tbtray-daemon: GNOME reports Thunderbird window minimized={minimized} focused={focused}"
                    );
                }
                handle.update(|tray| {
                    if tray.state.tb_pid.is_some() {
                        tray.state.tb_visible = Some(!minimized);
                        tray.state.tb_focused = Some(focused);
                    }
                });
            }
            Ok((false, _, _)) => {} // not found this tick -- leave state as-is, try again next poll
            Err(e) => log::warn!("tbtray-daemon: GNOME GetState failed: {e:#}"),
        }
    }
}

fn ping(connection: &Connection) -> zbus::Result<u32> {
    let reply = connection.call_method(
        Some(BRIDGE_DESTINATION),
        BRIDGE_PATH,
        Some(BRIDGE_INTERFACE),
        "Ping",
        &(),
    )?;
    reply.body().deserialize()
}

fn get_state(connection: &Connection, pid: u32) -> zbus::Result<(bool, bool, bool)> {
    let reply = connection.call_method(
        Some(BRIDGE_DESTINATION),
        BRIDGE_PATH,
        Some(BRIDGE_INTERFACE),
        "GetState",
        &(pid,),
    )?;
    reply.body().deserialize()
}

fn set_minimized(connection: &Connection, pid: u32, minimized: bool) -> zbus::Result<()> {
    connection.call_method(
        Some(BRIDGE_DESTINATION),
        BRIDGE_PATH,
        Some(BRIDGE_INTERFACE),
        "SetMinimized",
        &(pid, minimized),
    )?;
    Ok(())
}

fn activate(connection: &Connection, pid: u32) -> zbus::Result<()> {
    connection.call_method(
        Some(BRIDGE_DESTINATION),
        BRIDGE_PATH,
        Some(BRIDGE_INTERFACE),
        "Activate",
        &(pid,),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn does_not_rule_out_gnome_when_desktop_is_explicitly_gnome() {
        assert!(!is_definitely_not_gnome_from("GNOME"));
    }

    #[test]
    fn does_not_rule_out_gnome_case_insensitively_within_a_colon_separated_list() {
        assert!(!is_definitely_not_gnome_from("ubuntu:gnome"));
    }

    #[test]
    fn does_not_rule_out_gnome_when_the_value_is_entirely_empty() {
        assert!(!is_definitely_not_gnome_from(""));
    }

    #[test]
    fn rules_out_gnome_when_kde_is_explicitly_named() {
        assert!(is_definitely_not_gnome_from("KDE"));
    }

    #[test]
    fn rules_out_gnome_when_cosmic_is_explicitly_named() {
        assert!(is_definitely_not_gnome_from("COSMIC"));
    }

    // Takes the value as a parameter because changing the real environment isn't
    // safe while other tests are running.
    fn is_definitely_not_gnome_from(xdg_current_desktop: &str) -> bool {
        !xdg_current_desktop.is_empty()
            && !xdg_current_desktop
                .split(':')
                .any(|part| part.eq_ignore_ascii_case("gnome"))
    }
}
