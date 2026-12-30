//! Detecting, launching, and terminating Thunderbird itself.
//!
//! "Quit" from the tray menu deliberately bypasses the extension entirely: the
//! daemon just signals the process it knows about directly. This is far simpler
//! than routing a quit request through native messaging -> background page ->
//! privileged Experiment API, and it works even if the extension/event page is
//! wedged or not currently connected -- and it's the *only* thing that can work
//! at all against Flatpak Thunderbird, since native messaging doesn't function
//! there (see README.md).

use crate::sandbox;
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FLATPAK_APP_ID: &str = "org.mozilla.Thunderbird";
// A cold start (new profile, slow disk, immediate IMAP sync) can be slow, so
// allow plenty of time before reporting a launch failure.
const PID_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(45);
const PID_DISCOVERY_POLL: Duration = Duration::from_millis(200);
const PID_DISCOVERY_LOG_INTERVAL: Duration = Duration::from_secs(5);

pub struct Launched {
    pid: u32,
}

impl Launched {
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

/// Finds a way to start Thunderbird: a `thunderbird` binary on PATH first (covers
/// native distro packages), falling back to Flatpak if that's not installed.
///
/// The returned PID always comes from process discovery, never from the spawned
/// command. `flatpak run` against an already-running app hands off to it and
/// exits almost immediately, so its own PID is often not Thunderbird's, and
/// "Quit" would then signal the wrong process.
pub fn launch() -> Result<Launched> {
    if which("thunderbird").is_some() {
        spawn_and_reap(&mut sandbox::host_command("thunderbird"), "thunderbird")?;
        let pid = poll_for_pid(|| find_process_by_name("thunderbird"))
            .context("thunderbird was launched but never showed up in the process list")?;
        return Ok(Launched { pid });
    }

    if flatpak_has(FLATPAK_APP_ID) {
        spawn_and_reap(
            sandbox::host_command("flatpak").args(["run", FLATPAK_APP_ID]),
            "flatpak run org.mozilla.Thunderbird",
        )?;
        let pid = poll_for_pid(|| flatpak_running_pid(FLATPAK_APP_ID)).context(
            "flatpak run org.mozilla.Thunderbird exited but Thunderbird never showed up in `flatpak ps`",
        )?;
        return Ok(Launched { pid });
    }

    bail!("no `thunderbird` binary on PATH and no Flatpak install of {FLATPAK_APP_ID} found")
}

/// Spawns `cmd`, logs its stderr, and reaps it on a background thread so that a
/// child which exits quickly (e.g. `flatpak run` handing off to a running
/// instance) doesn't linger as a zombie under this long-running daemon.
fn spawn_and_reap(cmd: &mut Command, label: &'static str) -> Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {label}"))?;
    let mut stderr = child.stderr.take();
    std::thread::spawn(move || {
        if let Some(stderr) = &mut stderr {
            let mut buf = String::new();
            if stderr.read_to_string(&mut buf).is_ok() && !buf.trim().is_empty() {
                log::warn!("tbtray-daemon: {label} stderr: {}", buf.trim());
            }
        }
        match child.wait() {
            Ok(status) if !status.success() => {
                log::warn!("tbtray-daemon: {label} exited with {status}");
            }
            Err(e) => log::warn!("tbtray-daemon: failed to wait on {label}: {e}"),
            _ => {}
        }
    });
    Ok(())
}

fn poll_for_pid(mut discover: impl FnMut() -> Option<u32>) -> Option<u32> {
    let start = Instant::now();
    let deadline = start + PID_DISCOVERY_TIMEOUT;
    let mut next_log = start + PID_DISCOVERY_LOG_INTERVAL;
    loop {
        if let Some(pid) = discover() {
            return Some(pid);
        }
        let now = Instant::now();
        if now >= deadline {
            log_thunderbird_like_processes();
            return None;
        }
        if now >= next_log {
            log::info!(
                "tbtray-daemon: still waiting for Thunderbird to appear in the process list ({}s elapsed)",
                now.duration_since(start).as_secs()
            );
            next_log = now + PID_DISCOVERY_LOG_INTERVAL;
        }
        std::thread::sleep(PID_DISCOVERY_POLL);
    }
}

/// Finds a running Thunderbird: native packages by process name, Flatpak via
/// `flatpak ps`, since a sandboxed process may have a different name on the host.
///
/// Known limitation: this isn't scoped to a profile or session. If several
/// Thunderbird instances are running, the first match is used.
pub fn discover_running_pid() -> Option<u32> {
    find_process_by_name("thunderbird").or_else(|| flatpak_running_pid(FLATPAK_APP_ID))
}

/// Finds a process by scanning `/proc`, checking two signals because
/// `pgrep -x`-style exact matching misses some packages:
///
/// - `/proc/<pid>/comm`, the kernel-recorded name.
/// - `/proc/<pid>/exe`, the executable's path, for when `comm` differs (e.g. a
///   wrapper script).
///
/// A sandboxed daemon's `/proc` only shows its own PID namespace, so there the
/// host's `ps` is used instead.
fn find_process_by_name(name: &str) -> Option<u32> {
    if sandbox::is_sandboxed() {
        find_process_by_name_via_host_ps(name)
    } else {
        find_process_by_name_via_proc(name)
    }
}

fn find_process_by_name_via_proc(name: &str) -> Option<u32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue; // not a PID directory (e.g. /proc/self, /proc/cpuinfo)
        };
        if process_matches(pid, name) {
            return Some(pid);
        }
    }
    None
}

fn find_process_by_name_via_host_ps(name: &str) -> Option<u32> {
    let output = sandbox::host_command("ps")
        .args(["-eo", "pid=,comm="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_host_ps(&String::from_utf8_lossy(&output.stdout), name)
}

/// Separate from the `ps` call so it can be tested. `ps` reports the same
/// (15-character) name as `/proc/<pid>/comm`; there is no `exe` fallback here.
fn parse_host_ps(output: &str, name: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let line = line.trim();
        let mut fields = line.splitn(2, char::is_whitespace);
        let pid: u32 = fields.next()?.parse().ok()?;
        let comm = fields.next()?.trim();
        name_matches(comm, name).then_some(pid)
    })
}

fn process_matches(pid: u32, name: &str) -> bool {
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        if name_matches(comm.trim(), name) {
            return true;
        }
    }
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(filename) = exe.file_name().and_then(|f| f.to_str()) {
            if name_matches(filename, name) {
                return true;
            }
        }
    }
    false
}

/// Prefix match, because packages name the process differently: Fedora's runs as
/// `thunderbird-bin`, and others use names such as `thunderbird-esr`.
pub(crate) fn name_matches(candidate: &str, wanted: &str) -> bool {
    candidate.starts_with(wanted)
}

/// Diagnostic logged once discovery has given up: lists processes whose name
/// merely *contains* "thunderbird". That distinguishes a failed launch (none)
/// from a process under an unexpected name.
fn log_thunderbird_like_processes() {
    let found = if sandbox::is_sandboxed() {
        thunderbird_like_processes_via_host_ps()
    } else {
        thunderbird_like_processes_via_proc()
    };
    if found.is_empty() {
        log::warn!(
            "tbtray-daemon: no process ({}) has \"thunderbird\" in its comm name",
            if sandbox::is_sandboxed() {
                "on the host"
            } else {
                "anywhere in /proc"
            }
        );
    } else {
        log::warn!(
            "tbtray-daemon: found process(es) with \"thunderbird\" in their name that weren't an exact match: {}",
            found.join(", ")
        );
    }
}

fn thunderbird_like_processes_via_proc() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        log::warn!("tbtray-daemon: couldn't read /proc to look for Thunderbird-like processes");
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            let comm = comm.trim();
            if comm.to_lowercase().contains("thunderbird") {
                found.push(format!("pid {pid} comm={comm:?}"));
            }
        }
    }
    found
}

fn thunderbird_like_processes_via_host_ps() -> Vec<String> {
    let Ok(output) = sandbox::host_command("ps")
        .args(["-eo", "pid=,comm="])
        .output()
    else {
        log::warn!("tbtray-daemon: couldn't run host `ps` to look for Thunderbird-like processes");
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let mut fields = line.splitn(2, char::is_whitespace);
            let pid = fields.next()?;
            let comm = fields.next()?.trim();
            comm.to_lowercase()
                .contains("thunderbird")
                .then(|| format!("pid {pid} comm={comm:?}"))
        })
        .collect()
}

fn flatpak_running_pid(app_id: &str) -> Option<u32> {
    let output = sandbox::host_command("flatpak")
        .args(["ps", "--columns=application,pid"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_flatpak_ps(&String::from_utf8_lossy(&output.stdout), app_id)
}

/// Pulled out of `flatpak_running_pid` so the parsing logic is testable without
/// actually running `flatpak`. No assumption is made about whether a header row
/// is present: a header's "pid" column ("PID") simply won't parse as a number,
/// so it's skipped for free regardless.
fn parse_flatpak_ps(output: &str, app_id: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let app = fields.next()?;
        let pid = fields.next()?;
        (app == app_id).then(|| pid.parse().ok()).flatten()
    })
}

/// Graceful-then-forceful termination: SIGTERM first (Gecko's normal shutdown path
/// runs on SIGTERM), then SIGKILL if it hasn't exited after a few seconds.
pub fn quit(pid: u32) {
    if !signal(pid, "TERM") {
        log::warn!("tbtray-daemon: SIGTERM to pid {pid} failed (already exited?)");
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !is_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log::warn!("tbtray-daemon: pid {pid} still alive after SIGTERM, sending SIGKILL");
    signal(pid, "KILL");
}

/// Whether a tracked PID is still running. `watch_for_exit` in tray.rs polls
/// this, but only every few seconds, so callers about to act on a stored PID
/// should check it themselves. A native-messaging disconnect is not evidence of
/// exit: Thunderbird can unload the extension's event page while running.
///
/// A sandboxed daemon's own `/proc` only reflects its private PID namespace,
/// never the host's, so this PID -- always the *host* Thunderbird's -- has to
/// be checked via a host `kill -0` (the standard existence-check signal)
/// instead when sandboxed.
pub fn is_alive(pid: u32) -> bool {
    if sandbox::is_sandboxed() {
        return signal(pid, "0");
    }
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

fn signal(pid: u32, sig: &str) -> bool {
    sandbox::host_command("kill")
        .args([format!("-{sig}"), pid.to_string()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `$PATH` inside a sandbox only lists the sandbox's own (runtime-provided)
/// binaries, never anything installed on the host -- so whether the host has
/// a native `thunderbird` binary has to be asked of the host itself, via its
/// own `which`, when sandboxed.
fn which(bin: &str) -> Option<std::path::PathBuf> {
    if sandbox::is_sandboxed() {
        let output = sandbox::host_command("which").arg(bin).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return (!path.is_empty()).then(|| std::path::PathBuf::from(path));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|p| p.is_file())
}

fn flatpak_has(app_id: &str) -> bool {
    sandbox::host_command("flatpak")
        .args(["info", app_id])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_matches_a_real_running_process_by_its_own_comm_name() {
        let pid = std::process::id();
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .expect("this test's own /proc/<pid>/comm should be readable")
            .trim()
            .to_string();
        assert!(process_matches(pid, &comm));
    }

    #[test]
    fn process_does_not_match_an_unrelated_name() {
        let pid = std::process::id();
        assert!(!process_matches(pid, "definitely-not-a-real-process-name"));
    }

    #[test]
    fn matches_a_known_real_world_suffix_variant() {
        // Fedora's package runs under exactly this name.
        assert!(name_matches("thunderbird-bin", "thunderbird"));
    }

    #[test]
    fn does_not_match_an_unrelated_name_with_the_prefix_check() {
        assert!(!name_matches("something-else", "thunderbird"));
    }

    #[test]
    fn prefix_match_requires_the_prefix_to_actually_be_at_the_start() {
        assert!(!name_matches("not-thunderbird", "thunderbird"));
    }

    #[test]
    fn find_process_by_name_locates_a_real_running_process() {
        // Calls the `/proc` implementation directly: this test's PID is only
        // meaningful in its own PID namespace, and `find_process_by_name` would
        // query the host instead if the tests run inside a Flatpak sandbox.
        let pid = std::process::id();
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .expect("this test's own /proc/<pid>/comm should be readable")
            .trim()
            .to_string();
        assert_eq!(find_process_by_name_via_proc(&comm), Some(pid));
    }

    #[test]
    fn parses_pid_with_header_row() {
        let output = "Application               PID\norg.mozilla.Thunderbird   12345\n";
        assert_eq!(
            parse_flatpak_ps(output, "org.mozilla.Thunderbird"),
            Some(12345)
        );
    }

    #[test]
    fn parses_pid_without_header_row() {
        let output = "org.mozilla.Thunderbird 12345\n";
        assert_eq!(
            parse_flatpak_ps(output, "org.mozilla.Thunderbird"),
            Some(12345)
        );
    }

    #[test]
    fn finds_the_right_row_among_several_apps() {
        let output = "Application              PID\n\
                       org.gnome.Calculator      111\n\
                       org.mozilla.Thunderbird   222\n\
                       org.gnome.Calendar        333\n";
        assert_eq!(
            parse_flatpak_ps(output, "org.mozilla.Thunderbird"),
            Some(222)
        );
    }

    #[test]
    fn returns_none_when_app_not_running() {
        let output = "Application          PID\norg.gnome.Calculator  111\n";
        assert_eq!(parse_flatpak_ps(output, "org.mozilla.Thunderbird"), None);
    }

    #[test]
    fn returns_none_on_empty_output() {
        assert_eq!(parse_flatpak_ps("", "org.mozilla.Thunderbird"), None);
    }

    #[test]
    fn parse_host_ps_matches_a_real_world_suffix_variant() {
        let output = "   1234 thunderbird-bin\n";
        assert_eq!(parse_host_ps(output, "thunderbird"), Some(1234));
    }

    #[test]
    fn parse_host_ps_finds_the_right_row_among_several_processes() {
        let output = "    111 gnome-shell\n    222 thunderbird-bin\n    333 Xwayland\n";
        assert_eq!(parse_host_ps(output, "thunderbird"), Some(222));
    }

    #[test]
    fn parse_host_ps_returns_none_when_nothing_matches() {
        let output = "    111 gnome-shell\n    333 Xwayland\n";
        assert_eq!(parse_host_ps(output, "thunderbird"), None);
    }

    #[test]
    fn parse_host_ps_returns_none_on_empty_output() {
        assert_eq!(parse_host_ps("", "thunderbird"), None);
    }
}
