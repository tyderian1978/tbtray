//! Native messaging host shim.
//!
//! Thunderbird spawns this process (per the WebExtension native messaging protocol)
//! each time the extension calls `runtime.connectNative`, and kills it again when
//! that port disconnects. Its only job is to relay bytes between its own stdio
//! (already framed exactly like native messaging: 4-byte length prefix + JSON) and
//! the long-lived daemon's Unix socket. It never parses the JSON itself.
//!
//! The daemon must keep running after this process exits -- that's the whole reason
//! the tray icon and this shim are separate binaries.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

// XDG_RUNTIME_DIR is set by systemd-logind on every real KDE/GNOME/COSMIC session;
// the fallback only matters for oddball setups and doesn't need per-user naming
// since it's never expected to actually get hit.
fn socket_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/tbtray-fallback"));
    dir.join("tbtray").join("daemon.sock")
}

fn main() -> io::Result<()> {
    let path = socket_path();
    let sock = UnixStream::connect(&path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "tbtray-shim: failed to connect to daemon socket at {}: {e}",
                path.display()
            ),
        )
    })?;

    let mut sock_for_stdin = sock.try_clone()?;
    let mut sock_for_stdout = sock;

    // stdin -> socket, on its own thread; socket -> stdout on the main thread.
    // Each direction exits the whole process as soon as its own side hits
    // EOF/errors, rather than waiting for the other direction too -- otherwise
    // Thunderbird closing our stdin (the normal "port disconnected" signal) would
    // leave this process hanging forever waiting on the daemon to also hang up.
    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let _ = io::copy(&mut stdin, &mut sock_for_stdin);
        let _ = sock_for_stdin.shutdown(Shutdown::Write);
        std::process::exit(0);
    });

    // Not io::copy: std::io::Stdout is internally a LineWriter, which only
    // flushes on newlines -- native messaging frames are raw binary with no
    // newline guarantee, so an unflushed frame can sit in the buffer forever.
    let mut stdout = io::stdout();
    let mut buf = [0u8; 4096];
    loop {
        let n = match sock_for_stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
            break;
        }
    }
    Ok(())
}
