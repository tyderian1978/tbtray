//! The daemon's side of the Unix socket that `tbtray-shim` bridges to Thunderbird's
//! native-messaging port. Framing is identical to native messaging itself (see
//! `tbtray_proto::framing`), so the shim on the other end never decodes anything.
//!
//! The daemon must outlive any single connection (Thunderbird can restart, and the
//! shim process is killed/respawned by Thunderbird independently of us), so the
//! "current connection to push to" is tracked separately from the long-lived
//! listener loop, tagged with a generation counter to avoid a stale connection's
//! teardown clobbering a newer one's slot.

use crate::tray::TbTray;
use ksni::blocking::Handle;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tbtray_proto::{framing, DaemonToExt, ExtToDaemon, PROTOCOL_VERSION};

#[derive(Default)]
struct OutboundSlot {
    generation: u64,
    stream: Option<UnixStream>,
}

/// Shared handle to "wherever we should currently write `DaemonToExt` messages".
#[derive(Clone, Default)]
pub struct Outbound(Arc<Mutex<OutboundSlot>>);

impl Outbound {
    pub fn push(&self, msg: &DaemonToExt) {
        let mut slot = self.0.lock().unwrap();
        match slot.stream.as_mut() {
            Some(stream) => {
                if let Err(e) = framing::write_message(stream, msg) {
                    log::warn!("tbtray-daemon: failed to write {msg:?} to extension: {e}");
                    slot.stream = None;
                } else {
                    // Info, like the window bridges' own reports, so the debug
                    // window shows both sides of a Show/Hide round trip.
                    log::info!("tbtray-daemon: sent {msg:?} to extension");
                }
            }
            // Logged rather than silently dropped: a message lost here (e.g.
            // a WindowCommand::Show sent while the extension's native-messaging
            // port happens to be down) has no retry -- the caller decides what
            // else to do (e.g. `WindowCommand::Show` with nothing connected
            // falls back to launching Thunderbird -- see tray.rs), but this is
            // the one place that can note the message never went anywhere.
            None => log::warn!("tbtray-daemon: dropped {msg:?}, no extension connected"),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.0.lock().unwrap().stream.is_some()
    }
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/tbtray-fallback"));
    dir.join("tbtray").join("daemon.sock")
}

pub fn spawn_server(handle: Handle<TbTray>, outbound: Outbound) -> anyhow::Result<()> {
    let path = socket_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if path.exists() {
        std::fs::remove_file(&path)?; // stale socket from a previous run
    }
    let listener = UnixListener::bind(&path)?;
    log::info!("tbtray-daemon listening on {}", path.display());

    std::thread::spawn(move || {
        for conn in listener.incoming() {
            match conn {
                Ok(stream) => {
                    let handle = handle.clone();
                    let outbound = outbound.clone();
                    std::thread::spawn(move || handle_connection(stream, handle, outbound));
                }
                Err(e) => log::warn!("tbtray-daemon: accept failed: {e}"),
            }
        }
    });
    Ok(())
}

fn handle_connection(stream: UnixStream, handle: Handle<TbTray>, outbound: Outbound) {
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst);
    let write_half = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            log::error!("tbtray-daemon: failed to clone connection: {e}");
            return;
        }
    };
    {
        let mut slot = outbound.0.lock().unwrap();
        slot.generation = generation;
        slot.stream = Some(write_half);
    }
    log::info!("tbtray-daemon: extension connected (generation {generation})");

    let mut reader = stream;
    loop {
        match framing::read_message::<_, ExtToDaemon>(&mut reader) {
            Ok(Some(msg)) => handle_message(msg, &handle, &outbound),
            Ok(None) => {
                log::info!("tbtray-daemon: extension disconnected (generation {generation})");
                break;
            }
            Err(e) => {
                log::warn!("tbtray-daemon: connection error (generation {generation}): {e}");
                break;
            }
        }
    }

    let mut slot = outbound.0.lock().unwrap();
    if slot.generation == generation {
        slot.stream = None;
    }
    drop(slot);
    handle.update(|tray| tray.state.tb_visible = None);
}

fn handle_message(msg: ExtToDaemon, handle: &Handle<TbTray>, outbound: &Outbound) {
    match msg {
        ExtToDaemon::Hello { protocol_version } => {
            if protocol_version != PROTOCOL_VERSION {
                log::warn!(
                    "tbtray-daemon: extension protocol version {protocol_version} != daemon {PROTOCOL_VERSION}"
                );
            }
            let pause = handle
                .update(|tray| tray.state.effective_pause())
                .unwrap_or(tbtray_proto::PauseState::Active);
            outbound.push(&DaemonToExt::Welcome {
                protocol_version: PROTOCOL_VERSION,
                pause,
            });
            // Refresh visibility on every (re)connect: the extension keeps its
            // state across a background-page reload, but the daemon clears its
            // own copy on disconnect.
            outbound.push(&DaemonToExt::QueryVisibility);
        }
        ExtToDaemon::UnreadCount { total } => {
            handle.update(|tray| tray.state.unread_total = total);
        }
        ExtToDaemon::NewMail {
            folder_name,
            message_count,
        } => {
            log::info!("tbtray-daemon: {message_count} new message(s) in {folder_name}");
        }
        ExtToDaemon::VisibilityState { visible } => {
            // Same level as the window bridges' reports, so the debug window
            // shows which mechanism reported what.
            log::info!("tbtray-daemon: extension reports Thunderbird window visible={visible}");
            handle.update(|tray| tray.state.tb_visible = Some(visible));
        }
        ExtToDaemon::SettingChanged { message } => {
            log::info!("tbtray-daemon: extension setting changed: {message}");
        }
    }
}
