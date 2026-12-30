use crate::autostart;
use crate::config::{self, Config};
use crate::cosmic_window::CosmicWindowBridge;
use crate::debug_log::LogBuffer;
use crate::debug_server::DebugServer;
use crate::gnome_window::GnomeWindowBridge;
use crate::ipc::Outbound;
use crate::kde_window::KdeWindowBridge;
use crate::sandbox;
use crate::state::{epoch_ms_after, DaemonState};
use crate::thunderbird;
use ksni::blocking::Handle;
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Icon, MenuItem, ToolTip, Tray};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tbtray_proto::{DaemonToExt, PauseState, WindowAction};

/// How often `watch_for_exit` checks whether a tracked Thunderbird PID is
/// still alive. A few seconds is responsive enough for a human to not notice
/// the delay after quitting/crashing Thunderbird, without polling wastefully.
const PID_WATCH_POLL_INTERVAL: Duration = Duration::from_secs(3);

pub struct TbTray {
    pub state: DaemonState,
    pub outbound: Outbound,
    pub config: Config,
    log_buffer: Arc<LogBuffer>,
    debug_server: Option<DebugServer>,
    /// `None` unless running on KDE and the bridge's setup succeeded. An optional
    /// enhancement to the extension's own visibility reports; see
    /// `kde_window.rs`. Set asynchronously by the bridge thread.
    kde_bridge: Option<KdeWindowBridge>,
    /// Prevents a second bridge thread from being spawned while the first is
    /// still setting up, when `kde_bridge` is still `None`.
    kde_bridge_spawn_requested: bool,
    /// COSMIC counterpart to `kde_bridge`; see `cosmic_window.rs`. The bridges
    /// aren't behind a shared trait because their calls differ (KDE needs a PID
    /// each time, COSMIC holds a window handle). No coordination is needed
    /// either: each one stays unavailable where its mechanism doesn't exist.
    cosmic_bridge: Option<CosmicWindowBridge>,
    /// See `kde_bridge_spawn_requested`.
    cosmic_bridge_spawn_requested: bool,
    /// GNOME counterpart to `kde_bridge`; see `gnome_window.rs`.
    gnome_bridge: Option<GnomeWindowBridge>,
    /// See `kde_bridge_spawn_requested`.
    gnome_bridge_spawn_requested: bool,
    /// A handle to this same tray, injected once by `main.rs` right after
    /// `spawn()` returns. Needed so a background thread doing the slow
    /// launch/PID-discovery or quit work can report back into tray state
    /// without blocking the D-Bus callback that kicked it off -- see
    /// `show_or_launch` and `on_quit_clicked`.
    self_handle: Option<Handle<TbTray>>,
}

impl TbTray {
    pub fn new(outbound: Outbound, config: Config, log_buffer: Arc<LogBuffer>) -> Self {
        Self {
            state: DaemonState::default(),
            outbound,
            config,
            log_buffer,
            debug_server: None,
            kde_bridge: None,
            kde_bridge_spawn_requested: false,
            cosmic_bridge: None,
            cosmic_bridge_spawn_requested: false,
            gnome_bridge: None,
            gnome_bridge_spawn_requested: false,
            self_handle: None,
        }
    }

    pub fn set_self_handle(&mut self, handle: Handle<TbTray>) {
        self.self_handle = Some(handle);
    }

    /// Opens the debug page in the browser, starting its server the first time.
    fn open_debug_window(&mut self) {
        if !self.debug_server.as_ref().is_some_and(|s| s.is_running()) {
            let Some(handle) = self.self_handle.clone() else {
                log::error!("tbtray-daemon: no self-handle yet, cannot start debug server");
                return;
            };
            match DebugServer::start(handle, self.outbound.clone(), self.log_buffer.clone()) {
                Ok(server) => self.debug_server = Some(server),
                Err(e) => {
                    log::error!("tbtray-daemon: failed to start debug server: {e:#}");
                    return;
                }
            }
        }
        if let Some(server) = &self.debug_server {
            let url = format!("http://127.0.0.1:{}/", server.port());
            // On its own thread: this blocks, and zbus must not be used from a
            // ksni-dispatched context (see `kde_window.rs`).
            std::thread::spawn(move || open_in_browser(&url));
        }
    }

    /// Starts the KDE window-state bridge (see `kde_window.rs`). Never blocks:
    /// all setup happens on the bridge's own thread, which then calls
    /// `set_kde_bridge`. Only the first call has any effect.
    pub(crate) fn ensure_kde_bridge(&mut self) {
        if self.kde_bridge_spawn_requested {
            return;
        }
        self.kde_bridge_spawn_requested = true;
        let Some(handle) = self.self_handle.clone() else {
            log::error!("tbtray-daemon: no self-handle yet, cannot set up KDE window bridge");
            return;
        };
        KdeWindowBridge::spawn(handle);
    }

    /// Called by the KDE bridge's own dedicated thread once its D-Bus setup
    /// completes successfully -- see `KdeWindowBridge::spawn`.
    pub(crate) fn set_kde_bridge(&mut self, bridge: KdeWindowBridge) {
        self.kde_bridge = Some(bridge);
    }

    /// COSMIC counterpart to `ensure_kde_bridge` -- see `cosmic_window.rs`.
    pub(crate) fn ensure_cosmic_bridge(&mut self) {
        if self.cosmic_bridge_spawn_requested {
            return;
        }
        self.cosmic_bridge_spawn_requested = true;
        let Some(handle) = self.self_handle.clone() else {
            log::error!("tbtray-daemon: no self-handle yet, cannot set up COSMIC window bridge");
            return;
        };
        CosmicWindowBridge::spawn(handle);
    }

    /// Called by the COSMIC bridge's own dedicated thread once its Wayland
    /// setup completes successfully -- see `CosmicWindowBridge::spawn`.
    pub(crate) fn set_cosmic_bridge(&mut self, bridge: CosmicWindowBridge) {
        self.cosmic_bridge = Some(bridge);
    }

    /// GNOME counterpart to `ensure_kde_bridge` -- see `gnome_window.rs`.
    pub(crate) fn ensure_gnome_bridge(&mut self) {
        if self.gnome_bridge_spawn_requested {
            return;
        }
        self.gnome_bridge_spawn_requested = true;
        let Some(handle) = self.self_handle.clone() else {
            log::error!("tbtray-daemon: no self-handle yet, cannot set up GNOME window bridge");
            return;
        };
        GnomeWindowBridge::spawn(handle);
    }

    /// Called by the GNOME bridge's own dedicated thread once its D-Bus
    /// setup completes successfully -- see `GnomeWindowBridge::spawn`.
    pub(crate) fn set_gnome_bridge(&mut self, bridge: GnomeWindowBridge) {
        self.gnome_bridge = Some(bridge);
    }

    /// Tells every available bridge to watch this PID's window. Call this
    /// wherever `watch_for_exit` is called, i.e. when a PID is newly learned.
    /// COSMIC matches by `app_id`, so its `watch()` takes no PID.
    pub(crate) fn watch_window(&self, pid: u32) {
        if let Some(bridge) = &self.kde_bridge {
            bridge.watch_pid(pid);
        }
        if let Some(bridge) = &self.cosmic_bridge {
            bridge.watch();
        }
        if let Some(bridge) = &self.gnome_bridge {
            bridge.watch_pid(pid);
        }
    }

    /// Tells every available bridge to stop watching.
    fn stop_watching_window(&self) {
        if let Some(bridge) = &self.kde_bridge {
            bridge.stop_watching();
        }
        if let Some(bridge) = &self.cosmic_bridge {
            bridge.stop_watching();
        }
        if let Some(bridge) = &self.gnome_bridge {
            bridge.stop_watching();
        }
    }

    /// Sets the compositor's own minimized state through every available bridge,
    /// in addition to the extension's `WindowCommand`. Needed for showing:
    /// Gecko's `window.restore()` can report success while the window stays
    /// minimized (see `kde_window.rs`). Redundant but harmless for hiding.
    fn set_window_minimized(&self, minimized: bool) {
        if let (Some(bridge), Some(pid)) = (&self.kde_bridge, self.state.tb_pid) {
            bridge.set_minimized(pid, minimized);
        }
        if let (Some(bridge), Some(_)) = (&self.cosmic_bridge, self.state.tb_pid) {
            bridge.set_minimized(minimized);
        }
        if let (Some(bridge), Some(_)) = (&self.gnome_bridge, self.state.tb_pid) {
            bridge.set_minimized(minimized);
        }
    }

    /// Shows Thunderbird if it's running, or launches it if it's not. Never
    /// hides -- used by the show/hide toggle's "show" branch.
    ///
    /// A stored `tb_pid` can still go stale if Thunderbird quits some way
    /// other than the tray's own "Quit" faster than `watch_for_exit`'s poll
    /// notices -- re-check liveness here rather than trusting it, so a stale
    /// PID falls through to relaunching instead of silently pushing a Show
    /// command nobody's listening for.
    ///
    /// If no PID is tracked at all, try discovering an already-running
    /// Thunderbird (e.g. the daemon restarted while Thunderbird was already
    /// open, or Thunderbird was started manually rather than from the tray)
    /// before assuming none exists and launching a second instance.
    ///
    /// Launching runs on a background thread: resolving the real PID (see
    /// `thunderbird::launch`) can take a few seconds and involves polling
    /// `/proc` or `flatpak ps`, and blocking the D-Bus `Activate` call for that
    /// long would make the tray icon appear to hang.
    pub(crate) fn show_or_launch(&mut self) {
        if let Some(pid) = self.state.tb_pid {
            if thunderbird::is_alive(pid) {
                self.outbound.push(&DaemonToExt::WindowCommand {
                    action: WindowAction::Show,
                });
                self.set_window_minimized(false);
                return;
            }
            log::info!("tbtray-daemon: tracked pid {pid} is no longer alive, relaunching");
            self.state.tb_pid = None;
            self.state.tb_visible = None;
            self.state.tb_focused = None;
            self.stop_watching_window();
        }
        if let Some(pid) = thunderbird::discover_running_pid() {
            log::info!("tbtray-daemon: found an already-running Thunderbird (pid {pid})");
            self.state.tb_pid = Some(pid);
            self.watch_for_exit(pid);
            self.watch_window(pid);
            self.outbound.push(&DaemonToExt::WindowCommand {
                action: WindowAction::Show,
            });
            self.set_window_minimized(false);
            return;
        }
        let Some(handle) = self.self_handle.clone() else {
            log::error!("tbtray-daemon: no self-handle yet, cannot launch Thunderbird");
            return;
        };
        std::thread::spawn(move || match thunderbird::launch() {
            Ok(launched) => {
                let pid = launched.pid();
                log::info!("tbtray-daemon: launched Thunderbird (pid {pid})");
                handle.update(|tray| {
                    tray.state.tb_pid = Some(pid);
                    tray.watch_for_exit(pid);
                    tray.watch_window(pid);
                });
            }
            Err(e) => log::error!("tbtray-daemon: failed to launch Thunderbird: {e:#}"),
        });
    }

    /// Starts a background thread that polls `is_alive(pid)` and clears the
    /// tracked Thunderbird state the moment it's no longer running, rather
    /// than only noticing on the next Show/Hide click's stale-PID check.
    /// Covers any way Thunderbird can disappear that isn't the tray's own
    /// "Quit" -- crashed, killed from a task manager, closed by some other
    /// means outside this daemon's control.
    ///
    /// Call this only at the point a PID is newly learned (freshly launched,
    /// or freshly discovered), not on every `show_or_launch` -- a watcher is
    /// already running for any `tb_pid` that's currently `Some`, so starting
    /// a second one for the same PID would just waste a thread. The
    /// `tb_pid == Some(pid)` check on exit guards against a stale watcher
    /// (from a PID that's since been superseded by a newer launch) clobbering
    /// a different, newer PID's state.
    pub(crate) fn watch_for_exit(&self, pid: u32) {
        let Some(handle) = self.self_handle.clone() else {
            log::error!("tbtray-daemon: no self-handle yet, cannot watch pid {pid} for exit");
            return;
        };
        std::thread::spawn(move || {
            while thunderbird::is_alive(pid) {
                std::thread::sleep(PID_WATCH_POLL_INTERVAL);
            }
            handle.update(|tray| {
                if tray.state.tb_pid == Some(pid) {
                    log::info!("tbtray-daemon: Thunderbird (pid {pid}) is no longer running");
                    tray.state.tb_pid = None;
                    tray.state.tb_visible = None;
                    tray.state.tb_focused = None;
                    tray.stop_watching_window();
                }
            });
        });
    }

    /// Hides Thunderbird only if its window is visible *and* not known to be
    /// unfocused; otherwise shows or launches it. A window can lose focus without
    /// being minimized (screen lock, desktop switch, another app taking focus),
    /// and a click should then raise it rather than hide it.
    ///
    /// `needs_raise` tests for `Some(false)` because `None` means focus is
    /// unknown (no bridge available, or no report yet), in which case this falls
    /// back to a plain visibility toggle.
    fn on_show_hide_clicked(&mut self) {
        log::info!(
            "tbtray-daemon: tray clicked (tb_visible={:?}, tb_focused={:?})",
            self.state.tb_visible,
            self.state.tb_focused
        );
        let needs_raise = self.state.tb_focused == Some(false);
        if self.state.tb_visible == Some(true) && !needs_raise {
            self.outbound.push(&DaemonToExt::WindowCommand {
                action: WindowAction::Hide,
            });
            self.set_window_minimized(true);
        } else {
            self.show_or_launch();
            if needs_raise {
                self.activate_window();
            }
        }
    }

    /// Raises and focuses the window through every available bridge, bypassing
    /// Gecko's `window.focus()`, which Wayland doesn't let raise a window from
    /// the background.
    fn activate_window(&self) {
        if let (Some(bridge), Some(pid)) = (&self.kde_bridge, self.state.tb_pid) {
            bridge.activate(pid);
        }
        if let (Some(bridge), Some(_)) = (&self.cosmic_bridge, self.state.tb_pid) {
            bridge.activate();
        }
        if let (Some(bridge), Some(_)) = (&self.gnome_bridge, self.state.tb_pid) {
            bridge.activate();
        }
    }

    /// "Quit" always exits this tray daemon; it additionally quits Thunderbird
    /// too, unless "Quit Thunderbird on Exit" has been unchecked in Settings
    /// (in which case Thunderbird is left running with no tray to manage it,
    /// which is exactly what that setting is for). Runs on a background
    /// thread since `thunderbird::quit` can block for up to ~10s waiting for a
    /// graceful shutdown before it escalates to SIGKILL; that thread itself
    /// calls `std::process::exit` once it's done, so the process -- and every
    /// thread in it, including the one that spawned it -- goes away together
    /// rather than racing an exit against the quit sequence.
    fn on_quit_clicked(&mut self) {
        let pid = self.state.tb_pid.or_else(thunderbird::discover_running_pid);
        let quit_thunderbird_too = self.config.quit_thunderbird_on_exit;
        self.state.tb_pid = None;
        self.state.tb_visible = None;
        self.state.tb_focused = None;
        self.stop_watching_window();
        match pid {
            Some(pid) if quit_thunderbird_too => {
                log::info!("tbtray-daemon: quitting Thunderbird (pid {pid}) and exiting tbtray");
                std::thread::spawn(move || {
                    thunderbird::quit(pid);
                    std::process::exit(0);
                });
            }
            Some(pid) => {
                log::info!(
                    "tbtray-daemon: exiting tbtray, leaving Thunderbird (pid {pid}) running"
                );
                std::process::exit(0);
            }
            None => {
                log::info!(
                    "tbtray-daemon: Quit clicked, no Thunderbird process known -- exiting tbtray"
                );
                std::process::exit(0);
            }
        }
    }

    fn set_pause(&mut self, pause: PauseState) {
        self.state.pause = pause;
        self.outbound.push(&DaemonToExt::PauseChanged { pause });
    }

    fn toggle_start_on_launch(&mut self) {
        self.config.start_thunderbird_on_launch = !self.config.start_thunderbird_on_launch;
        config::save(&self.config);
        log::info!(
            "tbtray-daemon: Start Thunderbird on Launch set to {}",
            self.config.start_thunderbird_on_launch
        );
    }

    fn toggle_quit_on_exit(&mut self) {
        self.config.quit_thunderbird_on_exit = !self.config.quit_thunderbird_on_exit;
        config::save(&self.config);
        log::info!(
            "tbtray-daemon: Quit Thunderbird on Exit set to {}",
            self.config.quit_thunderbird_on_exit
        );
    }

    /// Toggles the systemd `--user` unit's own enabled/disabled state rather
    /// than a `config.rs` field -- see `autostart.rs` for why that's the
    /// single source of truth here. Re-reads the current state rather than
    /// trusting the checkbox that was just clicked, since it was itself
    /// derived from a live `is_enabled()` call in `menu()` moments earlier.
    fn toggle_autostart(&mut self) {
        let enable = !autostart::is_enabled();
        match autostart::set_enabled(enable) {
            Ok(()) => log::info!("tbtray-daemon: autostart on login set to {enable}"),
            Err(e) => {
                log::warn!("tbtray-daemon: failed to set autostart on login to {enable}: {e:#}")
            }
        }
    }

    fn show_hide_label(&self) -> String {
        match self.state.tb_visible {
            Some(true) => "Hide Thunderbird".into(),
            Some(false) => "Show Thunderbird".into(),
            None if self.state.tb_pid.is_some() => "Show Thunderbird".into(),
            None => "Start Thunderbird".into(),
        }
    }

    fn pause_label(&self) -> String {
        match crate::state::pause_status_text(self.state.effective_pause()) {
            Some(status) => format!("Notifications {status}"),
            None => "Pause Notifications".into(),
        }
    }
}

/// "Autostart on Login" is left out entirely under Flatpak: that build
/// installs no systemd `--user` unit for `autostart.rs` to manage -- see its
/// module doc.
fn settings_menu(tray: &TbTray) -> Vec<MenuItem<TbTray>> {
    let mut items: Vec<MenuItem<TbTray>> = vec![
        CheckmarkItem {
            label: "Start Thunderbird on Launch".into(),
            checked: tray.config.start_thunderbird_on_launch,
            activate: Box::new(|tray: &mut TbTray| tray.toggle_start_on_launch()),
            ..Default::default()
        }
        .into(),
        CheckmarkItem {
            label: "Quit Thunderbird on Exit".into(),
            checked: tray.config.quit_thunderbird_on_exit,
            activate: Box::new(|tray: &mut TbTray| tray.toggle_quit_on_exit()),
            ..Default::default()
        }
        .into(),
    ];
    if !sandbox::is_sandboxed() {
        items.push(
            CheckmarkItem {
                label: "Autostart on Login".into(),
                checked: autostart::is_enabled(),
                activate: Box::new(|tray: &mut TbTray| tray.toggle_autostart()),
                ..Default::default()
            }
            .into(),
        );
    }
    items.push(MenuItem::Separator);
    items.push(
        StandardItem {
            label: "Open Debug Window".into(),
            activate: Box::new(|tray: &mut TbTray| tray.open_debug_window()),
            ..Default::default()
        }
        .into(),
    );
    items
}

/// Opens `url` and says so in a notification: Wayland doesn't let a background
/// program raise the browser, so the new tab can otherwise go unnoticed.
fn open_in_browser(url: &str) {
    match std::process::Command::new("xdg-open").arg(url).spawn() {
        Ok(mut child) => {
            log::info!("tbtray-daemon: opened debug window at {url}");
            notify("Debug page opened in your browser", url);
            match child.wait() {
                Ok(status) if !status.success() => {
                    log::warn!("tbtray-daemon: xdg-open exited with {status}; visit {url} manually")
                }
                Err(e) => log::warn!("tbtray-daemon: failed to wait on xdg-open: {e}"),
                _ => {}
            }
        }
        Err(e) => {
            log::warn!("tbtray-daemon: couldn't open a browser ({e}); visit {url} manually");
            notify("Couldn't open a browser for the debug page", url);
        }
    }
}

/// Shows a desktop notification. Best-effort. Uses `zbus::blocking`, so call it
/// only from a plain thread.
fn notify(summary: &str, body: &str) {
    let hints: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let actions: &[&str] = &[];
    let result = zbus::blocking::Connection::session().and_then(|connection| {
        connection.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "TBTray",
                0u32,
                "tbtray-daemon",
                summary,
                body,
                actions,
                hints,
                -1i32,
            ),
        )
    });
    if let Err(e) = result {
        log::warn!("tbtray-daemon: couldn't show a notification: {e:#}");
    }
}

impl Tray for TbTray {
    fn id(&self) -> String {
        "tbtray".into()
    }

    fn title(&self) -> String {
        if self.state.unread_total > 0 {
            format!("TBTray \u{2014} {} unread", self.state.unread_total)
        } else {
            "TBTray".into()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![crate::badge::render(self.state.unread_total)]
    }

    fn tool_tip(&self) -> ToolTip {
        let mut lines = Vec::new();
        if self.state.unread_total > 0 {
            lines.push(format!("{} unread message(s)", self.state.unread_total));
        }
        if let Some(status) = crate::state::pause_status_text(self.state.effective_pause()) {
            lines.push(format!("Notifications {status}"));
        }
        ToolTip {
            title: "TBTray".into(),
            description: lines.join("<br/>"),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.on_show_hide_clicked();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.show_hide_label(),
                activate: Box::new(|tray: &mut Self| tray.on_show_hide_clicked()),
                ..Default::default()
            }
            .into(),
            SubMenu {
                label: self.pause_label(),
                submenu: vec![
                    StandardItem {
                        label: "Resume Notifications".into(),
                        enabled: !matches!(self.state.effective_pause(), PauseState::Active),
                        activate: Box::new(|tray: &mut Self| tray.set_pause(PauseState::Active)),
                        ..Default::default()
                    }
                    .into(),
                    MenuItem::Separator,
                    StandardItem {
                        label: "Pause for 1 hour".into(),
                        activate: Box::new(|tray: &mut Self| {
                            tray.set_pause(PauseState::PausedUntil {
                                epoch_ms: epoch_ms_after(Duration::from_secs(60 * 60)),
                            })
                        }),
                        ..Default::default()
                    }
                    .into(),
                    StandardItem {
                        label: "Pause until I resume".into(),
                        enabled: !matches!(
                            self.state.effective_pause(),
                            PauseState::PausedIndefinitely
                        ),
                        activate: Box::new(|tray: &mut Self| {
                            tray.set_pause(PauseState::PausedIndefinitely)
                        }),
                        ..Default::default()
                    }
                    .into(),
                ],
                ..Default::default()
            }
            .into(),
            SubMenu {
                label: "Settings".into(),
                submenu: settings_menu(self),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|tray: &mut Self| tray.on_quit_clicked()),
                ..Default::default()
            }
            .into(),
        ]
    }
}
