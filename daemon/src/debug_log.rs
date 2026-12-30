//! A `log::Log` implementation that does everything `env_logger` normally does
//! (respecting `RUST_LOG`, writing formatted lines to stderr) but additionally
//! keeps the most recent lines in memory, so the debug window can show them
//! without the user needing to go dig through `journalctl`/a terminal.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const MAX_LINES: usize = 300;

#[derive(Default)]
pub struct LogBuffer(Mutex<VecDeque<String>>);

impl LogBuffer {
    fn push(&self, line: String) {
        let mut buf = self.0.lock().unwrap();
        if buf.len() >= MAX_LINES {
            buf.pop_front();
        }
        buf.push_back(line);
    }

    /// Oldest first.
    pub fn snapshot(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().cloned().collect()
    }
}

/// What the in-memory buffer keeps, whatever `RUST_LOG` says: Info and above from
/// tbtray itself, but only warnings and errors from libraries. zbus logs every
/// D-Bus call at Info, which would push everything useful out of the buffer.
/// Stderr still follows `RUST_LOG`.
fn buffer_keeps(metadata: &log::Metadata) -> bool {
    let limit = if metadata.target().starts_with("tbtray") {
        log::LevelFilter::Info
    } else {
        log::LevelFilter::Warn
    };
    metadata.level() <= limit
}

struct DualLogger {
    inner: env_logger::Logger,
    buffer: Arc<LogBuffer>,
}

impl log::Log for DualLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.inner.enabled(metadata) || buffer_keeps(metadata)
    }

    fn log(&self, record: &log::Record) {
        if buffer_keeps(record.metadata()) {
            self.buffer.push(format!(
                "{} [{:<5}] {}",
                chrono::Local::now().format("%H:%M:%S"),
                record.level(),
                record.args()
            ));
        }
        if self.inner.enabled(record.metadata()) {
            self.inner.log(record);
        }
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

/// Installs the logger and returns a handle to the in-memory tail of recent
/// lines. Stderr output is the same as plain `env_logger`.
pub fn init() -> Arc<LogBuffer> {
    let buffer = Arc::new(LogBuffer::default());
    let inner = env_logger::Builder::from_default_env().build();
    let max_level = inner.filter().max(log::LevelFilter::Info);
    log::set_max_level(max_level);
    log::set_boxed_logger(Box::new(DualLogger {
        inner,
        buffer: buffer.clone(),
    }))
    .expect("logger already initialized");
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keeps(target: &str, level: log::Level) -> bool {
        buffer_keeps(&log::Metadata::builder().target(target).level(level).build())
    }

    #[test]
    fn keeps_our_info_but_only_library_warnings() {
        assert!(keeps("tbtray_daemon::tray", log::Level::Info));
        assert!(!keeps("tbtray_daemon::tray", log::Level::Debug));
        assert!(!keeps("zbus::object_server", log::Level::Info));
        assert!(keeps("zbus::object_server", log::Level::Warn));
    }
}
