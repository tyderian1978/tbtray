//! A tiny local-only HTTP server behind the tray's "Open Debug Window" item: one
//! auto-refreshing page with a live state snapshot and recent log messages, so
//! troubleshooting doesn't require `journalctl` or `RUST_LOG`. Bound to
//! 127.0.0.1 and started the first time it is needed.
//!
//! Once started it runs until the daemon exits. Don't add a way to stop it:
//! tiny_http keeps a stopped server's open connections alive without answering
//! them, and a browser that reuses one to reopen the page then loads forever.

use crate::debug_log::LogBuffer;
use crate::ipc::Outbound;
use crate::state::pause_status_text;
use crate::tray::TbTray;
use ksni::blocking::Handle;
use std::sync::Arc;
use std::thread::JoinHandle;

/// A fixed port, so that a tab left open across a daemon restart works again once
/// the page is reopened. Falls back to a random port if this one is taken.
const PREFERRED_PORT: u16 = 47990;

pub struct DebugServer {
    port: u16,
    thread: JoinHandle<()>,
}

impl DebugServer {
    pub fn start(
        handle: Handle<TbTray>,
        outbound: Outbound,
        logs: Arc<LogBuffer>,
    ) -> anyhow::Result<Self> {
        let server = tiny_http::Server::http(("127.0.0.1", PREFERRED_PORT)).or_else(|e| {
            log::warn!(
                "tbtray-daemon: debug server couldn't bind its usual port {PREFERRED_PORT} ({e}), falling back to a random port"
            );
            tiny_http::Server::http("127.0.0.1:0")
        }).map_err(|e| anyhow::anyhow!("failed to bind debug server: {e}"))?;
        let server = Self::serve(server, move |refresh_seconds| {
            render_page(&handle, &outbound, &logs, refresh_seconds)
        });
        log::info!(
            "tbtray-daemon: debug window at http://127.0.0.1:{}/",
            server.port
        );
        Ok(server)
    }

    /// Answers requests on a new thread. `render` turns a refresh interval into
    /// the page.
    fn serve(server: tiny_http::Server, render: impl Fn(u32) -> String + Send + 'static) -> Self {
        let port = server
            .server_addr()
            .to_ip()
            .map(|addr| addr.port())
            .unwrap_or(0);
        let thread = std::thread::spawn(move || loop {
            match server.recv() {
                Ok(request) => respond(request, port, &render),
                Err(e) => {
                    log::warn!("tbtray-daemon: debug server error: {e}");
                    break;
                }
            }
        });
        Self { port, thread }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// False only if the server thread gave up after an error.
    pub fn is_running(&self) -> bool {
        !self.thread.is_finished()
    }
}

fn respond(request: tiny_http::Request, port: u16, render: &impl Fn(u32) -> String) {
    let host = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Host"))
        .map(|h| h.value.as_str());
    let result = if is_local_host(host, port) {
        let content_type =
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
                .expect("static header is valid");
        let body = render(parse_refresh_seconds(request.url()));
        request.respond(tiny_http::Response::from_string(body).with_header(content_type))
    } else {
        request.respond(tiny_http::Response::from_string("Forbidden").with_status_code(403))
    };
    if let Err(e) = result {
        log::debug!("tbtray-daemon: debug page request failed: {e}");
    }
}

/// Only answer requests addressed to this server by its local name. Otherwise a
/// website could point its own domain at 127.0.0.1 and read the page (DNS
/// rebinding).
fn is_local_host(host: Option<&str>, port: u16) -> bool {
    host.is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A bug emoji, rendered as an inline SVG data URI -- no network request, no
/// separate icon file to ship, and it distinguishes this tab at a glance from
/// anything else in the browser's tab strip. Picked to match what this page
/// actually is (a debug/troubleshooting tool), not as a stand-in for a
/// project logo.
const FAVICON_HREF: &str =
    "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'><text y='.9em' font-size='90'>\u{1F41B}</text></svg>";

const DEFAULT_REFRESH_SECONDS: u32 = 2;
const MAX_REFRESH_SECONDS: u32 = 3600;
/// Quick-pick options shown as links on the page itself; 0 means "off" (no
/// `<meta refresh>` tag emitted at all, not "refresh immediately").
const REFRESH_OPTIONS_SECONDS: [u32; 6] = [1, 2, 5, 10, 30, 0];

/// Reads `?refresh=N` off the request URL (tiny_http hands back the raw
/// request-target, path and query string together) so the chosen interval
/// survives every subsequent auto-refresh -- a plain `<meta refresh>` with no
/// `url=` reloads the *current* URL, query string included. Falls back to the
/// default for a missing or unparseable value rather than erroring: this is a
/// cosmetic preference, not something worth failing a page load over.
fn parse_refresh_seconds(url: &str) -> u32 {
    let Some((_, query)) = url.split_once('?') else {
        return DEFAULT_REFRESH_SECONDS;
    };
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("refresh="))
        .and_then(|value| value.parse::<u32>().ok())
        .map(|n| n.min(MAX_REFRESH_SECONDS))
        .unwrap_or(DEFAULT_REFRESH_SECONDS)
}

fn render_refresh_controls(current: u32) -> String {
    REFRESH_OPTIONS_SECONDS
        .iter()
        .map(|&n| {
            let label = if n == 0 {
                "off".to_string()
            } else {
                format!("{n}s")
            };
            if n == current {
                format!("<strong>{label}</strong>")
            } else {
                format!(r#"<a href="?refresh={n}">{label}</a>"#)
            }
        })
        .collect::<Vec<_>>()
        .join(" &middot; ")
}

fn render_page(
    handle: &Handle<TbTray>,
    outbound: &Outbound,
    logs: &LogBuffer,
    refresh_seconds: u32,
) -> String {
    let (state, config) = handle
        .update(|tray| (tray.state.clone(), tray.config))
        .unwrap_or_default();
    let connected = outbound.is_connected();
    let pause_text =
        pause_status_text(state.effective_pause()).unwrap_or_else(|| "not paused".into());
    let visible = match state.tb_visible {
        Some(true) => "yes",
        Some(false) => "no (hidden/minimized)",
        None => "unknown",
    };
    let focused = match state.tb_focused {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown (no KDE/COSMIC/GNOME bridge, or not reported yet)",
    };
    let pid = state
        .tb_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| "none known".into());
    let log_lines = logs
        .snapshot()
        .iter()
        .rev()
        .map(|line| escape_html(line))
        .collect::<Vec<_>>()
        .join("\n");
    let refresh_meta = if refresh_seconds > 0 {
        format!(r#"<meta http-equiv="refresh" content="{refresh_seconds}">"#)
    } else {
        String::new()
    };
    let refresh_controls = render_refresh_controls(refresh_seconds);

    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
{refresh_meta}
<link rel="icon" href="{favicon}">
<title>TBTray debug</title>
<style>
  body {{ font: 13px monospace; margin: 1.5em; background: #1e1e1e; color: #ddd; }}
  h1 {{ font-size: 1.05em; font-weight: normal; color: #9cd; }}
  table {{ border-collapse: collapse; margin-bottom: 1.5em; }}
  td {{ padding: 0.2em 0.8em 0.2em 0; vertical-align: top; }}
  td.key {{ color: #9cd; }}
  pre {{ background: #111; padding: 0.8em; max-height: 60vh; overflow-y: auto; white-space: pre-wrap; margin: 0; }}
  .controls {{ margin-bottom: 1.5em; color: #999; }}
  .controls a {{ color: #6cf; text-decoration: none; }}
  .controls a:hover {{ text-decoration: underline; }}
  .controls strong {{ color: #ddd; }}
</style>
</head>
<body>
<h1>TBTray debug</h1>
<div class="controls">Auto-refresh: {refresh_controls}</div>
<table>
<tr><td class="key">Unread total</td><td>{unread}</td></tr>
<tr><td class="key">Notifications</td><td>{pause_text}</td></tr>
<tr><td class="key">Thunderbird visible</td><td>{visible}</td></tr>
<tr><td class="key">Thunderbird focused</td><td>{focused}</td></tr>
<tr><td class="key">Thunderbird PID</td><td>{pid}</td></tr>
<tr><td class="key">Extension connected</td><td>{connected}</td></tr>
<tr><td class="key">Start Thunderbird on Launch</td><td>{start_on_launch}</td></tr>
<tr><td class="key">Quit Thunderbird on Exit</td><td>{quit_on_exit}</td></tr>
</table>
<h1>Recent log messages (newest first)</h1>
<pre>{log_lines}</pre>
</body>
</html>
"#,
        refresh_meta = refresh_meta,
        favicon = FAVICON_HREF,
        refresh_controls = refresh_controls,
        unread = state.unread_total,
        pause_text = escape_html(&pause_text),
        visible = visible,
        focused = focused,
        pid = pid,
        connected = connected,
        start_on_launch = config.start_thunderbird_on_launch,
        quit_on_exit = config.quit_thunderbird_on_exit,
        log_lines = log_lines,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    fn test_server() -> DebugServer {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        DebugServer::serve(server, |refresh| format!("refresh={refresh}"))
    }

    /// Sends one request on an existing connection and returns the response.
    fn get(stream: &mut TcpStream, path: &str, host: &str) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut buf = [0u8; 4096];
        let mut response = String::new();
        while !response.contains("refresh=") && !response.contains("Forbidden") {
            let n = stream.read(&mut buf).expect("server should answer");
            assert!(n > 0, "connection closed early: {response}");
            response.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        response
    }

    #[test]
    fn answers_again_on_a_connection_the_browser_kept_open() {
        let server = test_server();
        let host = format!("127.0.0.1:{}", server.port());
        let mut stream = TcpStream::connect(&host).unwrap();
        assert!(get(&mut stream, "/?refresh=5", &host).contains("refresh=5"));
        assert!(get(&mut stream, "/", &host).contains("refresh=2"));
        assert!(server.is_running());
    }

    #[test]
    fn refuses_requests_for_another_host_name() {
        let server = test_server();
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let response = get(&mut stream, "/", "attacker.example");
        assert!(response.starts_with("HTTP/1.1 403"));
        assert!(!is_local_host(None, 47990));
        assert!(is_local_host(Some("localhost:47990"), 47990));
    }

    #[test]
    fn escapes_the_three_html_special_characters() {
        assert_eq!(
            escape_html("a < b && c > d"),
            "a &lt; b &amp;&amp; c &gt; d"
        );
    }

    #[test]
    fn leaves_plain_text_untouched() {
        assert_eq!(escape_html("pid 12345, connected"), "pid 12345, connected");
    }

    #[test]
    fn parses_a_valid_refresh_query_param() {
        assert_eq!(parse_refresh_seconds("/?refresh=5"), 5);
    }

    #[test]
    fn defaults_when_no_query_string_is_present() {
        assert_eq!(parse_refresh_seconds("/"), DEFAULT_REFRESH_SECONDS);
    }

    #[test]
    fn defaults_when_refresh_param_is_missing_or_unparseable() {
        assert_eq!(parse_refresh_seconds("/?foo=bar"), DEFAULT_REFRESH_SECONDS);
        assert_eq!(
            parse_refresh_seconds("/?refresh=notanumber"),
            DEFAULT_REFRESH_SECONDS
        );
    }

    #[test]
    fn zero_means_off_not_the_default() {
        assert_eq!(parse_refresh_seconds("/?refresh=0"), 0);
    }

    #[test]
    fn clamps_an_unreasonably_large_value() {
        assert_eq!(
            parse_refresh_seconds("/?refresh=999999999"),
            MAX_REFRESH_SECONDS
        );
    }

    #[test]
    fn refresh_controls_bolds_the_current_selection_and_links_the_rest() {
        let html = render_refresh_controls(5);
        assert!(html.contains("<strong>5s</strong>"));
        assert!(html.contains(r#"<a href="?refresh=2">2s</a>"#));
        assert!(html.contains(r#"<a href="?refresh=0">off</a>"#));
        assert!(!html.contains(r#"<a href="?refresh=5">"#));
    }
}
