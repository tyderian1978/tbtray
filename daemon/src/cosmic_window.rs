//! COSMIC window-state bridge, built on `cosmic-comp`'s own Wayland protocols.
//!
//! The COSMIC counterpart to `kde_window.rs`: keeps `tb_visible`/`tb_focused`
//! accurate when Thunderbird's window is minimized, restored, or focused
//! directly rather than through the tray. Also an optional enhancement; if the
//! protocols are missing, the tray relies on the extension's own reports.
//!
//! # Protocols
//!
//! `ext-foreign-toplevel-list-v1`, extended by
//! `zcosmic-toplevel-info-unstable-v1`, provides window state;
//! `zcosmic-toplevel-management-unstable-v1` provides `activate` and
//! `set_minimized`. Unlike KDE's private protocol, these are open to ordinary
//! clients: COSMIC's own taskbar applet uses them from a separate process.
//!
//! They identify windows by `app_id` and carry no PID. Thunderbird currently
//! reports `"thunderbird"` for both native and Flatpak builds (Mozilla bugs
//! 1921078, 1863262, 1856778); the Flatpak's reverse-DNS id is also accepted in
//! case that changes.
//!
//! # Threading
//!
//! The Wayland client stack used here has no async runtime, so the tokio hazard
//! described in `kde_window.rs` doesn't apply: callbacks run synchronously on
//! the bridge thread, and calling `Handle::update` from them is safe.
//!
//! Wayland requests must still be made from the bridge thread. The proxy objects
//! are `Send + Sync`, so calling one from elsewhere compiles and doesn't panic,
//! but the request may sit unflushed until some unrelated event wakes the loop.
//! `calloop::channel::Sender::send` wakes the loop, so all commands go through it.
//!
//! # Stability
//!
//! COSMIC's own components pin git revisions of these protocol crates instead of
//! using the crates.io releases, so expect churn. Every bind uses `try_new`, and
//! an unsupported compositor only disables this bridge.

use cosmic_client_toolkit::sctk::output::{OutputHandler, OutputState};
use cosmic_client_toolkit::sctk::reexports::calloop::{self, EventLoop};
use cosmic_client_toolkit::sctk::reexports::calloop_wayland_source::WaylandSource;
use cosmic_client_toolkit::sctk::registry::{ProvidesRegistryState, RegistryState};
use cosmic_client_toolkit::sctk::seat::{SeatHandler, SeatState};
use cosmic_client_toolkit::sctk::{delegate_output, delegate_registry, delegate_seat};
use cosmic_client_toolkit::toplevel_info::{ToplevelInfo, ToplevelInfoHandler, ToplevelInfoState};
use cosmic_client_toolkit::toplevel_management::{ToplevelManagerHandler, ToplevelManagerState};
use cosmic_client_toolkit::wayland_client::protocol::{wl_output, wl_seat};
use cosmic_client_toolkit::wayland_client::{Connection, QueueHandle, WEnum};
use cosmic_client_toolkit::{delegate_toplevel_info, delegate_toplevel_manager};
use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1;
use cosmic_protocols::toplevel_management::v1::client::zcosmic_toplevel_manager_v1::{
    self, ZcosmicToplelevelManagementCapabilitiesV1,
};
use ksni::blocking::Handle;
// Not re-exported by cosmic-client-toolkit, though its `ToplevelInfo` uses it.
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1;

use crate::tray::TbTray;

/// Shorthand for the base (non-COSMIC-specific) toplevel handle
/// `ToplevelInfoState` tracks every window under -- what `Watch`/the
/// `ToplevelInfoHandler` callbacks operate on. Distinct from
/// `zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1` (`ToplevelInfo::
/// cosmic_toplevel`), which is what `ToplevelManagerState`'s requests
/// (`activate`/`set_minimized`/...) actually need -- `with_cosmic_toplevel`
/// below is what bridges the two.
type ToplevelHandle = ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;

/// Same permissive rule as `is_definitely_not_kde` in `kde_window.rs`: only
/// rules COSMIC out when a different desktop is explicitly named. The real gate
/// is whether the compositor offers the protocols.
fn is_definitely_not_cosmic() -> bool {
    let xdg_current_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    !xdg_current_desktop.is_empty()
        && !xdg_current_desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case("cosmic"))
}

/// Prefix match for the same reason as `thunderbird::name_matches`, plus the
/// Flatpak's reverse-DNS id (see the module doc).
fn app_id_matches_thunderbird(app_id: &str) -> bool {
    crate::thunderbird::name_matches(app_id, "thunderbird")
        || app_id.eq_ignore_ascii_case("org.mozilla.thunderbird")
}

enum BridgeCommand {
    /// Takes no PID: these protocols match by `app_id` (see the module doc).
    Watch,
    StopWatching,
    /// Acts on the toplevel handle matched by `Watch`.
    SetMinimized(bool),
    Activate,
}

/// A thin handle to the bridge thread, safe to use from any context. Uses
/// calloop's channel rather than `std::sync::mpsc` because `send` must also wake
/// the event loop.
pub struct CosmicWindowBridge {
    commands: calloop::channel::Sender<BridgeCommand>,
}

impl CosmicWindowBridge {
    /// Spawns the bridge thread and returns immediately. Must never block, for
    /// the same reason as `KdeWindowBridge::spawn`.
    pub fn spawn(handle: Handle<TbTray>) {
        if is_definitely_not_cosmic() {
            log::info!(
                "tbtray-daemon: XDG_CURRENT_DESKTOP names a non-COSMIC desktop, skipping COSMIC-specific window state tracking"
            );
            return;
        }
        std::thread::spawn(move || run_bridge_thread(handle));
    }

    pub fn watch(&self) {
        let _ = self.commands.send(BridgeCommand::Watch);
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

struct AppData {
    handle: Handle<TbTray>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    toplevel_info_state: ToplevelInfoState,
    toplevel_manager_state: ToplevelManagerState,
    /// Whether `Watch` has been sent; `new_toplevel` ignores windows until then.
    watching: bool,
    current_toplevel: Option<ToplevelHandle>,
    exit: bool,
}

fn run_bridge_thread(handle: Handle<TbTray>) {
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "tbtray-daemon: couldn't connect to Wayland for COSMIC window tracking: {e:#}"
            );
            return;
        }
    };
    let (globals, event_queue) =
        match cosmic_client_toolkit::wayland_client::globals::registry_queue_init(&conn) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("tbtray-daemon: Wayland registry setup failed: {e:#}");
                return;
            }
        };
    let qh = event_queue.handle();
    let registry_state = RegistryState::new(&globals);

    // `try_new` rather than `new`, which panics if the protocol is missing.
    let Some(toplevel_info_state) = ToplevelInfoState::try_new(&registry_state, &qh) else {
        log::warn!(
            "tbtray-daemon: compositor doesn't support ext-foreign-toplevel-list-v1 -- COSMIC window tracking unavailable"
        );
        return;
    };
    let Some(toplevel_manager_state) = ToplevelManagerState::try_new(&registry_state, &qh) else {
        log::warn!(
            "tbtray-daemon: compositor doesn't support zcosmic-toplevel-management-unstable-v1 -- COSMIC window tracking unavailable"
        );
        return;
    };
    if toplevel_info_state.cosmic_toplevel_info.is_none() {
        log::warn!(
            "tbtray-daemon: compositor advertises ext-foreign-toplevel-list-v1 but not zcosmic-toplevel-info-unstable-v1 -- probably not COSMIC, or COSMIC is too old; window tracking unavailable"
        );
        return;
    }
    log::info!(
        "tbtray-daemon: confirmed zcosmic-toplevel-info/-management are present; COSMIC window watcher ready"
    );

    let mut event_loop: EventLoop<AppData> = match EventLoop::try_new() {
        Ok(l) => l,
        Err(e) => {
            log::warn!("tbtray-daemon: couldn't create COSMIC window bridge event loop: {e:#}");
            return;
        }
    };
    let loop_handle = event_loop.handle();
    if let Err(e) = WaylandSource::new(conn, event_queue).insert(loop_handle.clone()) {
        log::warn!(
            "tbtray-daemon: couldn't insert Wayland source into COSMIC bridge event loop: {e:#}"
        );
        return;
    }

    let (command_tx, command_rx) = calloop::channel::channel::<BridgeCommand>();
    if loop_handle
        .insert_source(command_rx, |event, _, app_data| match event {
            calloop::channel::Event::Msg(cmd) => app_data.handle_command(cmd),
            calloop::channel::Event::Closed => app_data.exit = true,
        })
        .is_err()
    {
        log::warn!("tbtray-daemon: couldn't insert command channel into COSMIC bridge event loop");
        return;
    }

    let mut app_data = AppData {
        handle: handle.clone(),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        toplevel_info_state,
        toplevel_manager_state,
        registry_state,
        watching: false,
        current_toplevel: None,
        exit: false,
    };

    // Register with the tray from here; `spawn` has already returned.
    handle.update(|tray| {
        tray.set_cosmic_bridge(CosmicWindowBridge {
            commands: command_tx,
        })
    });

    while !app_data.exit {
        if let Err(e) = event_loop.dispatch(None, &mut app_data) {
            log::warn!("tbtray-daemon: COSMIC window bridge event loop error: {e:#}");
            break;
        }
    }
}

impl AppData {
    fn handle_command(&mut self, cmd: BridgeCommand) {
        match cmd {
            BridgeCommand::Watch => {
                self.watching = true;
                self.current_toplevel = self.find_toplevel();
                if let Some(t) = self.current_toplevel.clone() {
                    self.report_state(&t);
                }
            }
            BridgeCommand::StopWatching => {
                self.watching = false;
                self.current_toplevel = None;
            }
            BridgeCommand::SetMinimized(minimized) => self.with_cosmic_toplevel(|manager, t| {
                if minimized {
                    manager.set_minimized(t);
                } else {
                    manager.unset_minimized(t);
                }
            }),
            BridgeCommand::Activate => {
                let Some(seat) = self.seat_state.seats().next() else {
                    log::warn!(
                        "tbtray-daemon: no wl_seat available, can't activate Thunderbird's window"
                    );
                    return;
                };
                self.with_cosmic_toplevel(|manager, t| manager.activate(t, &seat));
            }
        }
    }

    fn find_toplevel(&self) -> Option<ToplevelHandle> {
        self.toplevel_info_state
            .toplevels()
            .find(|info| app_id_matches_thunderbird(&info.app_id))
            .map(|info| info.foreign_toplevel.clone())
    }

    fn with_cosmic_toplevel(
        &self,
        f: impl FnOnce(
            &zcosmic_toplevel_manager_v1::ZcosmicToplevelManagerV1,
            &zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1,
        ),
    ) {
        let Some(foreign) = &self.current_toplevel else {
            log::warn!(
                "tbtray-daemon: no Thunderbird toplevel currently tracked, ignoring command"
            );
            return;
        };
        let Some(cosmic) = self
            .toplevel_info_state
            .info(foreign)
            .and_then(|i: &ToplevelInfo| i.cosmic_toplevel.clone())
        else {
            log::warn!("tbtray-daemon: tracked toplevel has no COSMIC extension handle yet, ignoring command");
            return;
        };
        f(&self.toplevel_manager_state.manager, &cosmic);
    }

    fn report_state(&mut self, t: &ToplevelHandle) {
        let Some(info) = self.toplevel_info_state.info(t) else {
            return;
        };
        let minimized = info
            .state
            .contains(&zcosmic_toplevel_handle_v1::State::Minimized);
        let activated = info
            .state
            .contains(&zcosmic_toplevel_handle_v1::State::Activated);
        self.handle.update(|tray| {
            if tray.state.tb_pid.is_some() {
                log::info!(
                    "tbtray-daemon: COSMIC reports Thunderbird toplevel minimized={minimized} activated={activated}"
                );
                tray.state.tb_visible = Some(!minimized);
                tray.state.tb_focused = Some(activated);
            }
        });
    }
}

impl ToplevelInfoHandler for AppData {
    fn toplevel_info_state(&mut self) -> &mut ToplevelInfoState {
        &mut self.toplevel_info_state
    }

    fn new_toplevel(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        toplevel: &ToplevelHandle,
    ) {
        if !self.watching || self.current_toplevel.is_some() {
            return;
        }
        let Some(info) = self.toplevel_info_state.info(toplevel) else {
            return;
        };
        if app_id_matches_thunderbird(&info.app_id) {
            log::info!(
                "tbtray-daemon: matched Thunderbird toplevel via app_id {:?}",
                info.app_id
            );
            self.current_toplevel = Some(toplevel.clone());
            self.report_state(toplevel);
        }
    }

    fn update_toplevel(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        toplevel: &ToplevelHandle,
    ) {
        if self.current_toplevel.as_ref() == Some(toplevel) {
            self.report_state(toplevel);
        }
    }

    fn toplevel_closed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        toplevel: &ToplevelHandle,
    ) {
        if self.current_toplevel.as_ref() == Some(toplevel) {
            self.current_toplevel = None;
            log::info!("tbtray-daemon: tracked Thunderbird toplevel closed");
        }
    }
}

impl ToplevelManagerHandler for AppData {
    fn toplevel_manager_state(&mut self) -> &mut ToplevelManagerState {
        &mut self.toplevel_manager_state
    }

    fn capabilities(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _capabilities: Vec<WEnum<ZcosmicToplelevelManagementCapabilitiesV1>>,
    ) {
        // Unused: every request here is best-effort and has no reply anyway.
    }
}

impl OutputHandler for AppData {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl SeatHandler for AppData {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: cosmic_client_toolkit::sctk::seat::Capability,
    ) {
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: cosmic_client_toolkit::sctk::seat::Capability,
    ) {
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ProvidesRegistryState for AppData {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    cosmic_client_toolkit::sctk::registry_handlers![OutputState, SeatState];
}

delegate_output!(AppData);
delegate_seat!(AppData);
delegate_registry!(AppData);
delegate_toplevel_info!(AppData);
delegate_toplevel_manager!(AppData);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_rule_out_cosmic_when_desktop_is_explicitly_cosmic() {
        assert!(!is_definitely_not_cosmic_from("COSMIC"));
    }

    #[test]
    fn does_not_rule_out_cosmic_case_insensitively_within_a_colon_separated_list() {
        assert!(!is_definitely_not_cosmic_from("ubuntu:cosmic"));
    }

    #[test]
    fn does_not_rule_out_cosmic_when_the_value_is_entirely_empty() {
        assert!(!is_definitely_not_cosmic_from(""));
    }

    #[test]
    fn rules_out_cosmic_when_kde_is_explicitly_named() {
        assert!(is_definitely_not_cosmic_from("KDE"));
    }

    #[test]
    fn rules_out_cosmic_when_gnome_is_explicitly_named() {
        assert!(is_definitely_not_cosmic_from("GNOME"));
    }

    fn is_definitely_not_cosmic_from(xdg_current_desktop: &str) -> bool {
        !xdg_current_desktop.is_empty()
            && !xdg_current_desktop
                .split(':')
                .any(|part| part.eq_ignore_ascii_case("cosmic"))
    }

    #[test]
    fn app_id_matches_a_plain_thunderbird_app_id() {
        assert!(app_id_matches_thunderbird("thunderbird"));
    }

    #[test]
    fn app_id_matches_a_known_real_world_suffix_variant() {
        assert!(app_id_matches_thunderbird("thunderbird-esr"));
    }

    #[test]
    fn app_id_matches_the_flatpak_reverse_dns_form_defensively() {
        assert!(app_id_matches_thunderbird("org.mozilla.Thunderbird"));
    }

    #[test]
    fn app_id_does_not_match_an_unrelated_app() {
        assert!(!app_id_matches_thunderbird("firefox"));
    }
}
