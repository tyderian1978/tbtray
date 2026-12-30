//! KDE Plasma window-state bridge, built on KWin's scripting D-Bus interface.
//!
//! Keeps the tray's Show/Hide state accurate when Thunderbird's window is
//! minimized, restored, or focused *directly* (taskbar, alt-tab, titlebar)
//! rather than through the tray. The WebExtension can't observe those changes:
//! Wayland doesn't report minimize state back to a client.
//!
//! This is an optional enhancement. Every D-Bus call may fail and is then just
//! logged; the tray still works from the extension's own reports.
//!
//! # Why KWin scripting
//!
//! KWin's private `org_kde_plasma_window_management` Wayland protocol exposes
//! the same state, but its spec says "Regular clients must not use this
//! protocol" and "Only one client can bind this interface at a time", and
//! Plasma's own taskbar is likely to be that client. KWin scripting is a
//! documented extension point (develop.kde.org/docs/plasma/kwin) and any number
//! of scripts can be loaded at once.
//!
//! # How it works
//!
//! The daemon loads small generated scripts into KWin. Scripts can call D-Bus
//! *out* via `callDBus()` but can't expose methods, so the daemon hosts
//! `eu.tbtray.WindowBridge1` for them to report to.
//!
//! - A persistent **watcher** finds the window by `pid` and reports changes to
//!   `minimized` and `active`.
//! - A one-shot **setter** writes KWin's `minimized` property. Gecko's
//!   `window.restore()` can't be relied on here: it reports success while the
//!   window stays minimized, probably because Gecko never learned that the
//!   window was minimized in the first place.
//! - A one-shot **activator** writes `workspace.activeWindow`, which raises and
//!   focuses the window. Gecko's `window.focus()` lacks the activation token
//!   Wayland requires, so it only makes the taskbar entry flash.
//!
//! # Threading rules
//!
//! ksni and zbus each run their own tokio runtime. A blocking call into either
//! one panics ("Cannot start a runtime from within a runtime") when made from a
//! worker thread of *any* tokio runtime, not only its own. Therefore:
//!
//! 1. Never call `zbus::blocking` from a ksni-dispatched context (a
//!    `Handle::update` closure or a `Tray` method).
//! 2. Never call `Handle::update` from a `#[zbus::interface]` method, since
//!    zbus dispatches those on its own workers.
//! 3. Never block a ksni-dispatched context waiting for this bridge.
//!
//! All D-Bus work and every `Handle::update` call here happens on one plain
//! thread (`run_bridge_thread`). Everything else only sends it a
//! `BridgeCommand`.
//!
//! # KWin hides script failures
//!
//! From KWin's source (`src/scripting/scripting.cpp`, Plasma 6):
//!
//! - `loadScript()` doesn't open the file. It returns `-1` only if a script with
//!   the same plugin name is already loaded.
//! - `run()` replies successfully even if the script throws. The error goes only
//!   to KWin's log (`journalctl --user | grep kwin_scripting`).
//! - `callDBus()` drops D-Bus errors unless its last argument is a callback.
//!
//! So the generated scripts pass a callback to every `callDBus()`, report
//! exceptions through `ReportScriptError`. The watcher also calls
//! `ReportScriptStarted` once set up, the only reliable sign that it is running.

use ksni::blocking::Handle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use zbus::blocking::Connection;

use crate::tray::TbTray;

const KWIN_SERVICE: &str = "org.kde.KWin";
const KWIN_SCRIPTING_PATH: &str = "/Scripting";
const KWIN_SCRIPTING_INTERFACE: &str = "org.kde.kwin.Scripting";
const KWIN_SCRIPT_INTERFACE: &str = "org.kde.kwin.Script";
/// Fixed, since only one watcher script is ever loaded at a time -- a new
/// `watch_pid` call always unloads whatever was registered under this name
/// first, so there's nothing to disambiguate between "generations" of script.
const WATCHER_PLUGIN_NAME: &str = "eu.tbtray.window-watcher";
/// Separate from `WATCHER_PLUGIN_NAME` so loading/unloading the one-shot
/// setter script (see `set_minimized`) never disturbs the persistent
/// watcher, and vice versa -- KWin tracks loaded scripts independently by
/// plugin name.
const SETTER_PLUGIN_NAME: &str = "eu.tbtray.window-setter";
/// Own plugin name for the same reason `SETTER_PLUGIN_NAME` has one:
/// isolates the one-shot activate script from both the persistent watcher
/// and the minimize/restore setter, so none of the three can clobber
/// another's loaded-script slot.
const ACTIVATE_PLUGIN_NAME: &str = "eu.tbtray.window-activator";

const BRIDGE_SERVICE: &str = "eu.tbtray.WindowBridge";
const BRIDGE_PATH: &str = "/eu/tbtray/WindowBridge";
const BRIDGE_INTERFACE: &str = "eu.tbtray.WindowBridge1";

/// Rules KDE *out* only when a different desktop is explicitly named. An empty
/// or missing value means "try anyway": `XDG_CURRENT_DESKTOP` isn't guaranteed
/// to reach a `systemd --user` service even on a real KDE session, and a false
/// negative would silently disable this bridge. `kwin_service_present` gives
/// the definitive answer later, on the bridge thread.
fn is_definitely_not_kde() -> bool {
    let xdg_current_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    !xdg_current_desktop.is_empty()
        && !xdg_current_desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case("kde"))
}

enum BridgeCommand {
    WatchPid(u32),
    StopWatching,
    SetMinimized(u32, bool),
    Activate(u32),
    ReportMinimized(bool),
    ReportActive(bool),
    ReportScriptStarted,
    ReportScriptError(String),
}

/// The D-Bus object the generated KWin scripts call back into. zbus dispatches
/// these methods on its own tokio workers, so they must NOT call
/// `Handle::update` (see "Threading rules" in the module doc). They only send a
/// message to the bridge thread.
struct MinimizedReporter {
    events: Sender<BridgeCommand>,
}

#[zbus::interface(name = "eu.tbtray.WindowBridge1")]
impl MinimizedReporter {
    /// Takes no `pid`: it always refers to whatever the current watcher script
    /// is watching, and a plain bool avoids depending on which D-Bus integer
    /// type KWin picks for a JS number.
    fn report_minimized(&self, minimized: bool) {
        let _ = self.events.send(BridgeCommand::ReportMinimized(minimized));
    }

    /// Focus counterpart to `report_minimized`. Tracked separately because a
    /// window can be unfocused without being minimized.
    fn report_active(&self, active: bool) {
        let _ = self.events.send(BridgeCommand::ReportActive(active));
    }

    /// Called once the script has finished setting up. The only positive sign
    /// that it is running, since `run()` replies successfully even on failure.
    fn report_script_started(&self) {
        let _ = self.events.send(BridgeCommand::ReportScriptStarted);
    }

    /// Called from the script's `catch` blocks. D-Bus-level failures don't throw
    /// in the script; they appear in KWin's log instead (see the module doc).
    fn report_script_error(&self, message: String) {
        let _ = self.events.send(BridgeCommand::ReportScriptError(message));
    }
}

/// A thin handle to the bridge thread. Its methods only queue a command, so they
/// are safe to call from any context, including ksni-dispatched ones.
pub struct KdeWindowBridge {
    commands: Sender<BridgeCommand>,
}

impl KdeWindowBridge {
    /// Spawns the bridge thread and returns immediately. Must never block, not
    /// even to wait for a "ready" signal: `ensure_kde_bridge` calls this from
    /// inside a ksni-dispatched closure. The thread registers itself through
    /// `set_kde_bridge` once its D-Bus setup succeeds, and only logs if it fails.
    pub fn spawn(handle: Handle<TbTray>) {
        if is_definitely_not_kde() {
            log::info!(
                "tbtray-daemon: XDG_CURRENT_DESKTOP names a non-KDE desktop, skipping KDE-specific window state tracking"
            );
            return;
        }
        std::thread::spawn(move || run_bridge_thread(handle));
    }

    /// (Re)starts watching the given PID's window, replacing any previous watch.
    pub fn watch_pid(&self, pid: u32) {
        let _ = self.commands.send(BridgeCommand::WatchPid(pid));
    }

    /// Idempotent -- safe to send even if nothing is currently loaded.
    pub fn stop_watching(&self) {
        let _ = self.commands.send(BridgeCommand::StopWatching);
    }

    /// Sets KWin's own `minimized` property for the PID's window, because
    /// Gecko's `window.restore()` can't be relied on (see the module doc).
    pub fn set_minimized(&self, pid: u32, minimized: bool) {
        let _ = self
            .commands
            .send(BridgeCommand::SetMinimized(pid, minimized));
    }

    /// Raises and focuses the PID's window through KWin's `activeWindow`,
    /// bypassing Gecko's `window.focus()` (see the module doc).
    pub fn activate(&self, pid: u32) {
        let _ = self.commands.send(BridgeCommand::Activate(pid));
    }
}

/// Runs on its own plain thread for the daemon's lifetime: sets up the D-Bus
/// connection, registers the bridge with the tray, then processes commands until
/// every `Sender` is dropped.
fn run_bridge_thread(handle: Handle<TbTray>) {
    let (command_tx, command_rx) = mpsc::channel::<BridgeCommand>();
    let reporter = MinimizedReporter {
        events: command_tx.clone(),
    };
    let connection = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.name(BRIDGE_SERVICE))
        .and_then(|b| b.serve_at(BRIDGE_PATH, reporter))
        .and_then(|b| b.build());
    let connection = match connection {
        Ok(connection) => connection,
        Err(e) => {
            log::warn!("tbtray-daemon: couldn't set up the KDE window-state D-Bus bridge: {e:#}");
            return;
        }
    };

    // Diagnostic only; gates nothing. If KWin isn't on the bus, every later
    // script call will fail too, and this line says why.
    match kwin_service_present(&connection) {
        Ok(true) => log::info!(
            "tbtray-daemon: confirmed org.kde.KWin is present on the session bus; KWin-scripting window watcher ready"
        ),
        Ok(false) => log::warn!(
            "tbtray-daemon: org.kde.KWin was not found on the session bus -- KDE-specific window state tracking will not work here"
        ),
        Err(e) => log::warn!("tbtray-daemon: couldn't check whether org.kde.KWin is present: {e:#}"),
    }

    handle.update(|tray| {
        tray.set_kde_bridge(KdeWindowBridge {
            commands: command_tx,
        })
    });

    for command in command_rx {
        match command {
            BridgeCommand::WatchPid(pid) => watch_pid(&connection, pid),
            BridgeCommand::StopWatching => stop_watching(&connection),
            BridgeCommand::SetMinimized(pid, minimized) => {
                set_minimized(&connection, pid, minimized)
            }
            BridgeCommand::Activate(pid) => activate(&connection, pid),
            // `Handle::update` is safe here because this plain thread has never
            // been a tokio worker. It would panic inside `MinimizedReporter`.
            BridgeCommand::ReportMinimized(minimized) => {
                handle.update(|tray| {
                    // Ignore a late report from a just-unloaded watcher after
                    // Thunderbird has already exited.
                    if tray.state.tb_pid.is_some() {
                        log::info!(
                            "tbtray-daemon: KWin reports Thunderbird window minimized={minimized}"
                        );
                        tray.state.tb_visible = Some(!minimized);
                    }
                });
            }
            BridgeCommand::ReportActive(active) => {
                handle.update(|tray| {
                    if tray.state.tb_pid.is_some() {
                        log::info!(
                            "tbtray-daemon: KWin reports Thunderbird window active={active}"
                        );
                        tray.state.tb_focused = Some(active);
                    }
                });
            }
            BridgeCommand::ReportScriptStarted => {
                log::info!("tbtray-daemon: KWin window watcher script confirmed running");
            }
            BridgeCommand::ReportScriptError(message) => {
                log::error!("tbtray-daemon: KWin window watcher script error: {message}");
            }
        }
    }
}

fn kwin_service_present(connection: &Connection) -> zbus::Result<bool> {
    let reply = connection.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(KWIN_SERVICE,),
    )?;
    reply.body().deserialize()
}

fn watch_pid(connection: &Connection, pid: u32) {
    stop_watching(connection);
    let script_path = script_path("kwin-watcher.js");
    if let Err(e) = std::fs::write(&script_path, watcher_script_source(pid)) {
        log::warn!("tbtray-daemon: couldn't write KWin watcher script: {e}");
        return;
    }
    match load_and_run(connection, &script_path, WATCHER_PLUGIN_NAME) {
        Ok(()) => log::info!(
            "tbtray-daemon: asked KWin to watch Thunderbird (pid {pid}) for minimize/restore -- \
             waiting for the script's own confirmation (see kwin_scripting journal / debug \
             window log for whether it actually started)"
        ),
        Err(e) => log::warn!("tbtray-daemon: failed to start KWin window watcher: {e:#}"),
    }
}

/// Idempotent -- safe to call even if nothing is currently loaded (KWin just
/// reports `false`, or the call errors, either of which is ignored).
fn stop_watching(connection: &Connection) {
    unload_script(connection, WATCHER_PLUGIN_NAME);
}

/// Sets KWin's `minimized` property for the PID's window via a one-shot script:
/// load, run, then unload.
fn set_minimized(connection: &Connection, pid: u32, minimized: bool) {
    let script_path = script_path("kwin-setter.js");
    if let Err(e) = std::fs::write(&script_path, setter_script_source(pid, minimized)) {
        log::warn!("tbtray-daemon: couldn't write KWin set-minimized script: {e}");
        return;
    }
    let result = load_and_run(connection, &script_path, SETTER_PLUGIN_NAME);
    // Safe to unload immediately: KWin only sends `run()`'s reply after the
    // script's top-level body, which is the whole action, has finished.
    unload_script(connection, SETTER_PLUGIN_NAME);
    match result {
        Ok(()) => log::info!(
            "tbtray-daemon: asked KWin directly to set Thunderbird (pid {pid}) minimized={minimized}"
        ),
        Err(e) => log::warn!("tbtray-daemon: failed to set window state via KWin scripting: {e:#}"),
    }
}

/// Raises and focuses the PID's window via a one-shot script, with the same
/// load/run/unload sequence as `set_minimized`.
fn activate(connection: &Connection, pid: u32) {
    let script_path = script_path("kwin-activator.js");
    if let Err(e) = std::fs::write(&script_path, activate_script_source(pid)) {
        log::warn!("tbtray-daemon: couldn't write KWin activate script: {e}");
        return;
    }
    let result = load_and_run(connection, &script_path, ACTIVATE_PLUGIN_NAME);
    unload_script(connection, ACTIVATE_PLUGIN_NAME);
    match result {
        Ok(()) => {
            log::info!("tbtray-daemon: asked KWin directly to activate Thunderbird (pid {pid})")
        }
        Err(e) => log::warn!("tbtray-daemon: failed to activate window via KWin scripting: {e:#}"),
    }
}

fn unload_script(connection: &Connection, plugin_name: &str) {
    let _: zbus::Result<zbus::Message> = connection.call_method(
        Some(KWIN_SERVICE),
        KWIN_SCRIPTING_PATH,
        Some(KWIN_SCRIPTING_INTERFACE),
        "unloadScript",
        &(plugin_name,),
    );
}

fn load_and_run(
    connection: &Connection,
    script_path: &Path,
    plugin_name: &str,
) -> anyhow::Result<()> {
    let path_str = script_path.to_string_lossy().into_owned();
    let reply = connection.call_method(
        Some(KWIN_SERVICE),
        KWIN_SCRIPTING_PATH,
        Some(KWIN_SCRIPTING_INTERFACE),
        "loadScript",
        &(path_str, plugin_name),
    )?;
    let script_id: i32 = reply.body().deserialize()?;
    // -1 means only that this plugin name is still registered, e.g. because an
    // earlier unload failed. It says nothing about the script's contents.
    anyhow::ensure!(
        script_id >= 0,
        "loadScript returned -1: a script named {plugin_name:?} is still registered \
         (unloadScript may not have taken effect)"
    );
    let script_object_path = format!("{KWIN_SCRIPTING_PATH}/Script{script_id}");
    connection.call_method(
        Some(KWIN_SERVICE),
        script_object_path.as_str(),
        Some(KWIN_SCRIPT_INTERFACE),
        "run",
        &(),
    )?;
    Ok(())
}

/// Reuses the same runtime directory as the extension's Unix socket
/// (`ipc::socket_path`) rather than duplicating its `XDG_RUNTIME_DIR`
/// fallback logic. `file_name` distinguishes the persistent watcher's script
/// from the one-shot setter's, so a setter run can never clobber a watcher
/// script that happens to be mid-write (or vice versa).
fn script_path(file_name: &str) -> PathBuf {
    let dir = crate::ipc::socket_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    dir.join(file_name)
}

fn watcher_script_source(pid: u32) -> String {
    format!(
        r#"(function() {{
    var targetPid = {pid};
    var SERVICE = "{service}";
    var PATH = "{path}";
    var IFACE = "{iface}";

    // Passing any callback, even a no-op, makes KWin log D-Bus-level failures
    // (`journalctl --user | grep kwin_scripting`). Without one, callDBus()
    // drops them silently.
    function onDBusReply() {{}}

    function reportError(context, err) {{
        var msg = (err && err.stack) ? String(err.stack) : String(err);
        callDBus(SERVICE, PATH, IFACE, "ReportScriptError", context + ": " + msg, onDBusReply);
    }}

    function reportState(win) {{
        try {{
            callDBus(SERVICE, PATH, IFACE, "ReportMinimized", Boolean(win.minimized), onDBusReply);
        }} catch (err) {{
            reportError("reportState(pid=" + targetPid + ")", err);
        }}
    }}

    // Tracked separately from minimized: a window can be unfocused without
    // being minimized.
    function reportFocusState(win) {{
        try {{
            callDBus(SERVICE, PATH, IFACE, "ReportActive", Boolean(win.active), onDBusReply);
        }} catch (err) {{
            reportError("reportFocusState(pid=" + targetPid + ")", err);
        }}
    }}

    function checkWindow(win) {{
        try {{
            if (win.pid !== targetPid) {{
                return;
            }}
            win.minimizedChanged.connect(function() {{
                try {{
                    reportState(win);
                }} catch (err) {{
                    reportError("minimizedChanged callback", err);
                }}
            }});
            win.activeChanged.connect(function() {{
                try {{
                    reportFocusState(win);
                }} catch (err) {{
                    reportError("activeChanged callback", err);
                }}
            }});
            reportState(win);
            reportFocusState(win);
        }} catch (err) {{
            reportError("checkWindow", err);
        }}
    }}

    try {{
        workspace.windowList().forEach(function(win) {{
            try {{
                checkWindow(win);
            }} catch (err) {{
                reportError("windowList.forEach", err);
            }}
        }});

        workspace.windowAdded.connect(function(win) {{
            try {{
                checkWindow(win);
            }} catch (err) {{
                reportError("windowAdded callback", err);
            }}
        }});

        callDBus(SERVICE, PATH, IFACE, "ReportScriptStarted", onDBusReply);
    }} catch (err) {{
        reportError("top-level init", err);
    }}
}})();
"#,
        pid = pid,
        service = BRIDGE_SERVICE,
        path = BRIDGE_PATH,
        iface = BRIDGE_INTERFACE,
    )
}

/// One-shot script that writes KWin's `minimized` property for the PID's window.
/// `{minimized}` renders as a JS `true`/`false` literal in the source text, so
/// no D-Bus type conversion is involved.
fn setter_script_source(pid: u32, minimized: bool) -> String {
    format!(
        r#"(function() {{
    var SERVICE = "{service}";
    var PATH = "{path}";
    var IFACE = "{iface}";
    function onDBusReply() {{}}
    try {{
        var windows = workspace.windowList();
        var found = false;
        for (var i = 0; i < windows.length; i++) {{
            if (windows[i].pid === {pid}) {{
                windows[i].minimized = {minimized};
                found = true;
                break;
            }}
        }}
        if (!found) {{
            callDBus(SERVICE, PATH, IFACE, "ReportScriptError", "setMinimized: no window found for pid {pid}", onDBusReply);
        }}
    }} catch (err) {{
        var msg = (err && err.stack) ? String(err.stack) : String(err);
        callDBus(SERVICE, PATH, IFACE, "ReportScriptError", "setMinimized(pid={pid}, minimized={minimized}): " + msg, onDBusReply);
    }}
}})();
"#,
        service = BRIDGE_SERVICE,
        path = BRIDGE_PATH,
        iface = BRIDGE_INTERFACE,
        pid = pid,
        minimized = minimized,
    )
}

/// One-shot script that raises and focuses the PID's window by writing
/// `workspace.activeWindow`. Also sets `demandsAttention`, so the taskbar entry
/// flashes if some window rule prevents the raise.
fn activate_script_source(pid: u32) -> String {
    format!(
        r#"(function() {{
    var SERVICE = "{service}";
    var PATH = "{path}";
    var IFACE = "{iface}";
    function onDBusReply() {{}}
    try {{
        var windows = workspace.windowList();
        var found = false;
        for (var i = 0; i < windows.length; i++) {{
            if (windows[i].pid === {pid}) {{
                workspace.activeWindow = windows[i];
                windows[i].demandsAttention = true;
                found = true;
                break;
            }}
        }}
        if (!found) {{
            callDBus(SERVICE, PATH, IFACE, "ReportScriptError", "activate: no window found for pid {pid}", onDBusReply);
        }}
    }} catch (err) {{
        var msg = (err && err.stack) ? String(err.stack) : String(err);
        callDBus(SERVICE, PATH, IFACE, "ReportScriptError", "activate(pid={pid}): " + msg, onDBusReply);
    }}
}})();
"#,
        service = BRIDGE_SERVICE,
        path = BRIDGE_PATH,
        iface = BRIDGE_INTERFACE,
        pid = pid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_rule_out_kde_when_desktop_is_explicitly_kde() {
        assert!(!is_definitely_not_kde_from("KDE"));
    }

    #[test]
    fn does_not_rule_out_kde_case_insensitively_within_a_colon_separated_list() {
        assert!(!is_definitely_not_kde_from("ubuntu:kde"));
    }

    #[test]
    fn does_not_rule_out_kde_when_the_value_is_entirely_empty() {
        // An empty value is plausible under `systemd --user` even on KDE.
        assert!(!is_definitely_not_kde_from(""));
    }

    #[test]
    fn rules_out_kde_when_gnome_is_explicitly_named() {
        assert!(is_definitely_not_kde_from("GNOME"));
    }

    #[test]
    fn rules_out_kde_when_cosmic_is_explicitly_named() {
        assert!(is_definitely_not_kde_from("COSMIC"));
    }

    // `is_definitely_not_kde` itself reads the real environment directly, so
    // these tests go through a thin wrapper taking the value as a parameter
    // rather than mutating process-wide env vars (which isn't safe across
    // concurrently-running tests).
    fn is_definitely_not_kde_from(xdg_current_desktop: &str) -> bool {
        !xdg_current_desktop.is_empty()
            && !xdg_current_desktop
                .split(':')
                .any(|part| part.eq_ignore_ascii_case("kde"))
    }

    #[test]
    fn watcher_script_embeds_the_target_pid_and_bridge_address() {
        let script = watcher_script_source(424242);
        assert!(script.contains("424242"));
        assert!(script.contains(BRIDGE_SERVICE));
        assert!(script.contains(BRIDGE_PATH));
        assert!(script.contains(BRIDGE_INTERFACE));
        assert!(script.contains("ReportMinimized"));
    }

    #[test]
    fn watcher_script_also_tracks_focus_alongside_minimized_state() {
        let script = watcher_script_source(424242);
        assert!(script.contains("activeChanged"));
        assert!(script.contains("ReportActive"));
        assert!(script.contains(".active"));
    }

    #[test]
    fn watcher_script_reports_start_and_wraps_setup_in_try_catch() {
        let script = watcher_script_source(1);
        assert!(script.contains("ReportScriptStarted"));
        assert!(script.contains("ReportScriptError"));
        assert!(script.contains("try {"));
        assert!(script.contains("catch (err)"));
    }

    #[test]
    fn watcher_script_always_passes_a_calldbus_callback() {
        // Without the callback, KWin drops D-Bus failures (see the module doc).
        let script = watcher_script_source(1);
        // Matches actual call sites (all of which invoke callDBus(SERVICE, ...))
        // rather than the doc comment above `onDBusReply` that merely mentions
        // "callDBus()" in prose.
        for line in script.lines().filter(|l| l.contains("callDBus(SERVICE")) {
            assert!(
                line.contains("onDBusReply)"),
                "callDBus call missing trailing callback: {line}"
            );
        }
    }

    #[test]
    fn setter_script_embeds_pid_and_desired_state_as_js_literals() {
        let script = setter_script_source(424242, true);
        assert!(script.contains("424242"));
        assert!(script.contains(".minimized = true"));

        let script = setter_script_source(424242, false);
        assert!(script.contains(".minimized = false"));
    }

    #[test]
    fn setter_script_reports_errors_via_the_same_bridge() {
        let script = setter_script_source(1, true);
        assert!(script.contains(BRIDGE_SERVICE));
        assert!(script.contains(BRIDGE_PATH));
        assert!(script.contains(BRIDGE_INTERFACE));
        assert!(script.contains("ReportScriptError"));
        assert!(script.contains("try {"));
        assert!(script.contains("catch (err)"));
    }

    #[test]
    fn activate_script_embeds_pid_and_sets_active_window_and_demands_attention() {
        let script = activate_script_source(424242);
        assert!(script.contains("424242"));
        assert!(script.contains("workspace.activeWindow = windows[i]"));
        assert!(script.contains(".demandsAttention = true"));
    }

    #[test]
    fn activate_script_reports_errors_via_the_same_bridge() {
        let script = activate_script_source(1);
        assert!(script.contains(BRIDGE_SERVICE));
        assert!(script.contains(BRIDGE_PATH));
        assert!(script.contains(BRIDGE_INTERFACE));
        assert!(script.contains("ReportScriptError"));
        assert!(script.contains("try {"));
        assert!(script.contains("catch (err)"));
    }
}
