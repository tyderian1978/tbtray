mod autostart;
mod badge;
mod config;
mod cosmic_window;
mod debug_log;
mod debug_server;
mod gnome_window;
mod ipc;
mod kde_window;
mod sandbox;
mod state;
mod thunderbird;
mod tray;

use ksni::blocking::TrayMethods;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tray::TbTray;

fn main() -> anyhow::Result<()> {
    let log_buffer = debug_log::init();

    let config = config::load();
    let outbound = ipc::Outbound::default();
    let tb_tray = TbTray::new(outbound.clone(), config, log_buffer);

    // Sandboxed apps generally can't own an arbitrary D-Bus well-known name
    // (`org.kde.StatusNotifierItem-<pid>-<id>`) -- ksni's own docs call this
    // out explicitly and provide disable_dbus_name() for exactly this case,
    // falling back to registering under the connection's own unique name
    // instead (see daemon/src/sandbox.rs and flatpak/eu.tbtray.TBTray.yml).
    let spawn_result = if sandbox::is_sandboxed() {
        tb_tray.disable_dbus_name(true).spawn()
    } else {
        tb_tray.spawn()
    };
    let handle = spawn_result.map_err(|e| anyhow::anyhow!("failed to spawn tray icon: {e}"))?;
    log::info!("tbtray-daemon: tray icon registered");

    // Self-handle needed so show_or_launch (called just below, and later from
    // menu clicks) can report the launched PID back from its own background
    // thread -- see tray.rs for why launching can't block the caller.
    let self_handle = handle.clone();
    handle.update(|tray| tray.set_self_handle(self_handle));

    // Best-effort, KDE-only: watches Thunderbird's actual window state via
    // KWin scripting, so the Show/Hide label stays accurate even when the
    // window is minimized/restored directly rather than through the tray.
    // No-ops on GNOME/COSMIC -- see kde_window.rs.
    handle.update(|tray| tray.ensure_kde_bridge());
    // COSMIC counterpart to the above -- see cosmic_window.rs. No-ops on
    // KDE/GNOME/unknown desktops.
    handle.update(|tray| tray.ensure_cosmic_bridge());
    // GNOME counterpart to the above -- see gnome_window.rs. No-ops on
    // KDE/COSMIC/unknown desktops, and requires the companion "TbTray
    // Window Bridge" GNOME Shell extension to actually report anything.
    handle.update(|tray| tray.ensure_gnome_bridge());

    // Unconditional, regardless of "start on launch": if Thunderbird is
    // already running (e.g. this daemon restarted while Thunderbird stayed
    // up), find it now so the tray's Show/Hide label is accurate from the
    // start rather than defaulting to "Start Thunderbird" until the first
    // click happens to trigger discovery.
    handle.update(|tray| {
        if let Some(pid) = thunderbird::discover_running_pid() {
            log::info!(
                "tbtray-daemon: found an already-running Thunderbird at startup (pid {pid})"
            );
            tray.state.tb_pid = Some(pid);
            tray.watch_for_exit(pid);
            tray.watch_window(pid);
        }
    });

    if config.start_thunderbird_on_launch {
        handle.update(|tray| tray.show_or_launch());
    }

    ipc::spawn_server(handle.clone(), outbound)?;

    // The tray's D-Bus service and the socket server both run on their own
    // background threads; this thread just waits for a termination signal so
    // it can honor "Quit Thunderbird on Exit" before the process actually exits.
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    if let Some(sig) = signals.forever().next() {
        log::info!("tbtray-daemon: received signal {sig}, shutting down");
        let (quit_on_exit, tb_pid) = handle
            .update(|tray| (tray.config.quit_thunderbird_on_exit, tray.state.tb_pid))
            .unwrap_or((false, None));
        if quit_on_exit {
            if let Some(pid) = tb_pid.or_else(thunderbird::discover_running_pid) {
                log::info!("tbtray-daemon: quitting Thunderbird (pid {pid}) on exit");
                thunderbird::quit(pid);
            }
        }
    }

    Ok(())
}
