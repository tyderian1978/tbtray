//! Shared message types and wire framing for the tbtray daemon <-> shim <-> extension link.
//!
//! The framing matches WebExtension native messaging exactly (4-byte length prefix,
//! native byte order, followed by UTF-8 JSON) and is reused end-to-end on the Unix
//! socket between `tbtray-shim` and `tbtray-daemon`, so the shim never needs to
//! parse JSON at all -- it only ever copies bytes.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ExtToDaemon {
    Hello {
        protocol_version: u32,
    },
    UnreadCount {
        total: u32,
    },
    NewMail {
        folder_name: String,
        message_count: u32,
    },
    VisibilityState {
        visible: bool,
    },
    /// Sent when a setting on the extension's options page changes, so that the
    /// daemon's log and debug window show it.
    SettingChanged {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DaemonToExt {
    Welcome {
        protocol_version: u32,
        pause: PauseState,
    },
    PauseChanged {
        pause: PauseState,
    },
    WindowCommand {
        action: WindowAction,
    },
    QueryVisibility,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum WindowAction {
    Show,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PauseState {
    Active,
    PausedUntil { epoch_ms: i64 },
    PausedIndefinitely,
}

/// Length-prefixed frame I/O shared by the daemon's socket server and (conceptually)
/// by the native messaging wire itself. The shim never calls into this module -- it
/// only ever moves the same bytes between stdio and the socket unexamined.
pub mod framing {
    use std::io::{self, Read, Write};

    pub fn write_frame<W: Write>(w: &mut W, json: &[u8]) -> io::Result<()> {
        w.write_all(&(json.len() as u32).to_ne_bytes())?;
        w.write_all(json)?;
        w.flush()
    }

    /// Returns `Ok(None)` on a clean EOF before any bytes of the next frame arrive.
    pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
        let mut len_buf = [0u8; 4];
        if let Err(e) = r.read_exact(&mut len_buf) {
            return if e.kind() == io::ErrorKind::UnexpectedEof {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let len = u32::from_ne_bytes(len_buf) as usize;
        let mut buf = vec![0u8; len];
        r.read_exact(&mut buf)?;
        Ok(Some(buf))
    }

    pub fn write_message<W: Write, T: serde::Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
        let json = serde_json::to_vec(msg)?;
        write_frame(w, &json)
    }

    pub fn read_message<R: Read, T: serde::de::DeserializeOwned>(
        r: &mut R,
    ) -> io::Result<Option<T>> {
        match read_frame(r)? {
            Some(buf) => Ok(Some(serde_json::from_slice(&buf)?)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn roundtrip_ext(msg: ExtToDaemon) {
        let mut buf = Vec::new();
        framing::write_message(&mut buf, &msg).unwrap();
        let mut cursor = Cursor::new(buf);
        let decoded: ExtToDaemon = framing::read_message(&mut cursor).unwrap().unwrap();
        assert_eq!(msg, decoded);
    }

    fn roundtrip_daemon(msg: DaemonToExt) {
        let mut buf = Vec::new();
        framing::write_message(&mut buf, &msg).unwrap();
        let mut cursor = Cursor::new(buf);
        let decoded: DaemonToExt = framing::read_message(&mut cursor).unwrap().unwrap();
        assert_eq!(msg, decoded);
    }

    #[test]
    fn roundtrips_every_ext_to_daemon_variant() {
        roundtrip_ext(ExtToDaemon::Hello {
            protocol_version: PROTOCOL_VERSION,
        });
        roundtrip_ext(ExtToDaemon::UnreadCount { total: 42 });
        roundtrip_ext(ExtToDaemon::NewMail {
            folder_name: "INBOX".into(),
            message_count: 3,
        });
        roundtrip_ext(ExtToDaemon::VisibilityState { visible: true });
        roundtrip_ext(ExtToDaemon::SettingChanged {
            message: "closeToTrayEnabled changed to true".into(),
        });
    }

    #[test]
    fn roundtrips_every_daemon_to_ext_variant() {
        roundtrip_daemon(DaemonToExt::Welcome {
            protocol_version: PROTOCOL_VERSION,
            pause: PauseState::Active,
        });
        roundtrip_daemon(DaemonToExt::PauseChanged {
            pause: PauseState::PausedUntil {
                epoch_ms: 1_700_000_000_000,
            },
        });
        roundtrip_daemon(DaemonToExt::PauseChanged {
            pause: PauseState::PausedIndefinitely,
        });
        roundtrip_daemon(DaemonToExt::WindowCommand {
            action: WindowAction::Show,
        });
        roundtrip_daemon(DaemonToExt::WindowCommand {
            action: WindowAction::Hide,
        });
        roundtrip_daemon(DaemonToExt::QueryVisibility);
    }

    // Asserts the literal JSON because background.js reads `pause.type`. A Rust
    // roundtrip passes with any serde representation, so it can't catch a missing
    // `#[serde(tag = "type")]`.
    #[test]
    fn pause_state_serializes_with_a_type_tag_matching_the_extension() {
        assert_eq!(
            serde_json::to_string(&PauseState::Active).unwrap(),
            r#"{"type":"Active"}"#
        );
        assert_eq!(
            serde_json::to_string(&PauseState::PausedIndefinitely).unwrap(),
            r#"{"type":"PausedIndefinitely"}"#
        );
        assert_eq!(
            serde_json::to_string(&PauseState::PausedUntil { epoch_ms: 42 }).unwrap(),
            r#"{"type":"PausedUntil","epoch_ms":42}"#
        );
    }

    #[test]
    fn read_frame_returns_none_on_clean_eof() {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let result: Option<Vec<u8>> = framing::read_frame(&mut cursor).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn multiple_frames_read_back_in_order() {
        let mut buf = Vec::new();
        framing::write_message(&mut buf, &ExtToDaemon::UnreadCount { total: 1 }).unwrap();
        framing::write_message(&mut buf, &ExtToDaemon::UnreadCount { total: 2 }).unwrap();
        let mut cursor = Cursor::new(buf);
        let first: ExtToDaemon = framing::read_message(&mut cursor).unwrap().unwrap();
        let second: ExtToDaemon = framing::read_message(&mut cursor).unwrap().unwrap();
        assert_eq!(first, ExtToDaemon::UnreadCount { total: 1 });
        assert_eq!(second, ExtToDaemon::UnreadCount { total: 2 });
    }
}
