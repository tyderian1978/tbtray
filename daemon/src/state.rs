use chrono::TimeZone;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tbtray_proto::PauseState;

/// Everything the tray menu needs to render itself. Kept in the daemon because it
/// must be right even with no extension connected (Thunderbird not running, or
/// its event page idle).
#[derive(Debug, Clone)]
pub struct DaemonState {
    pub unread_total: u32,
    pub pause: PauseState,
    /// `None` means unknown: Thunderbird isn't running or hasn't reported yet.
    /// Updated by the extension and, where available, by a desktop bridge
    /// (`kde_window.rs`, `cosmic_window.rs`, `gnome_window.rs`) that reads the
    /// compositor's real state. The extension alone misses changes made outside
    /// the tray.
    pub tb_visible: Option<bool>,
    /// Whether Thunderbird's window has focus. Distinct from `tb_visible`: a
    /// window can be unfocused without being minimized. `None` means unknown.
    /// Only the desktop bridges write this; the extension can't observe focus
    /// reliably.
    pub tb_focused: Option<bool>,
    pub tb_pid: Option<u32>,
}

impl Default for DaemonState {
    fn default() -> Self {
        Self {
            unread_total: 0,
            pause: PauseState::Active,
            tb_visible: None,
            tb_focused: None,
            tb_pid: None,
        }
    }
}

impl DaemonState {
    /// Collapses an elapsed `PausedUntil` back to `Active`. Checking this lazily
    /// whenever a label is drawn or a handshake answered means we don't need a
    /// background timer thread just to expire pauses on time.
    pub fn effective_pause(&self) -> PauseState {
        match self.pause {
            PauseState::PausedUntil { epoch_ms } if epoch_ms <= now_epoch_ms() => {
                PauseState::Active
            }
            other => other,
        }
    }
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(i64::MAX)
}

pub fn epoch_ms_after(duration: Duration) -> i64 {
    now_epoch_ms().saturating_add(duration.as_millis() as i64)
}

/// Human-readable "why notifications are currently paused", for the tray's
/// menu label and tooltip. `None` means notifications aren't paused at all.
pub fn pause_status_text(pause: PauseState) -> Option<String> {
    match pause {
        PauseState::Active => None,
        PauseState::PausedIndefinitely => Some("paused indefinitely".to_string()),
        PauseState::PausedUntil { epoch_ms } => {
            let until = chrono::Local
                .timestamp_millis_opt(epoch_ms)
                .single()
                .map(|dt| dt.format("%-I:%M %p").to_string())
                .unwrap_or_else(|| "soon".to_string());
            Some(format!("paused until {until}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_pause_is_unaffected() {
        let state = DaemonState {
            pause: PauseState::Active,
            ..Default::default()
        };
        assert_eq!(state.effective_pause(), PauseState::Active);
    }

    #[test]
    fn indefinite_pause_is_unaffected() {
        let state = DaemonState {
            pause: PauseState::PausedIndefinitely,
            ..Default::default()
        };
        assert_eq!(state.effective_pause(), PauseState::PausedIndefinitely);
    }

    #[test]
    fn future_paused_until_stays_paused() {
        let epoch_ms = now_epoch_ms() + 60_000;
        let state = DaemonState {
            pause: PauseState::PausedUntil { epoch_ms },
            ..Default::default()
        };
        assert_eq!(
            state.effective_pause(),
            PauseState::PausedUntil { epoch_ms }
        );
    }

    #[test]
    fn elapsed_paused_until_collapses_to_active() {
        let epoch_ms = now_epoch_ms() - 1;
        let state = DaemonState {
            pause: PauseState::PausedUntil { epoch_ms },
            ..Default::default()
        };
        assert_eq!(state.effective_pause(), PauseState::Active);
    }

    #[test]
    fn active_has_no_status_text() {
        assert_eq!(pause_status_text(PauseState::Active), None);
    }

    #[test]
    fn indefinite_status_text_says_so() {
        assert_eq!(
            pause_status_text(PauseState::PausedIndefinitely),
            Some("paused indefinitely".to_string())
        );
    }

    #[test]
    fn paused_until_status_text_mentions_a_time() {
        let epoch_ms = now_epoch_ms() + 60 * 60 * 1000;
        let text = pause_status_text(PauseState::PausedUntil { epoch_ms }).unwrap();
        assert!(text.starts_with("paused until "));
        assert!(text.contains("AM") || text.contains("PM"));
    }
}
