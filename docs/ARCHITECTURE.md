# Architecture

## Components

```
Thunderbird
  └─ TbTray Bridge (extension/)
       │  native messaging: length-prefixed JSON on stdin/stdout
     tbtray-shim (shim/)
       │  the same bytes, over a Unix socket
     tbtray-daemon (daemon/) ── tray icon (StatusNotifierItem)
       │
       └─ window bridge: KWin scripts, GNOME Shell extension, or COSMIC protocols
```

| Path | Purpose |
|---|---|
| `daemon/` | Tray icon and menu, badge, Thunderbird start/quit, settings, debug page |
| `shim/` | Started by Thunderbird for each connection; copies bytes without parsing them |
| `proto/` | Message types and framing |
| `extension/` | Unread counts, notifications, options page |
| `extension/experiments/windowControl/` | Privileged code for close-to-tray and show/hide |
| `gnome-extension/` | TbTray Window Bridge, the companion GNOME Shell extension |

The daemon and shim are separate because Thunderbird starts and kills the
native-messaging program with each connection, while the tray icon has to stay. Pause
state is kept in the daemon for the same reason.

`background.js` has its own copy of the message format and `PROTOCOL_VERSION`. Change it
together with `proto/`. A Rust round-trip test can't catch a mismatch between the two, so
`proto/` also has a test for the literal JSON of the pause state.

## Window state

This is the hard part of the project. Several obvious approaches don't work, so read
this section before changing it.

### What the extension can and can't do

- **There is no public API for intercepting a close.** `windows.onRemoved` fires
  afterwards, hence the privileged Experiment API.
- **The titlebar X on the last window doesn't fire a cancelable `close` event**
  ([Mozilla bug 1273218](https://bugzilla.mozilla.org/show_bug.cgi?id=1273218)). The
  extension overrides `window.close` as well as listening for the event.
- **A window can't tell whether it is minimized.** Wayland doesn't report this to the
  client, so `windowState` is unreliable. `sizemodechange` doesn't help, because it also
  fires for maximize and fullscreen. The extension therefore records what it did itself.
- **`window.restore()` may do nothing** on Wayland while appearing to succeed.
- **`window.focus()` can't raise a window from the background.** Wayland requires an
  activation token from the focused window, so the taskbar entry just flashes.
- **`nsIBaseWindow.visibility = false` couldn't be reliably undone**, so hidden windows
  are minimized and stay in the taskbar.

### Desktop bridges

The daemon closes these gaps by asking the compositor. Each bridge fills in the same two
fields, `tb_visible` and `tb_focused`, and can also minimize, restore, and activate the
window. All of them are optional: without one, tbtray uses the extension's own reports.

| Desktop | Mechanism | Finds the window by |
|---|---|---|
| KDE (`kde_window.rs`) | Generated KWin scripts that call back over D-Bus | PID |
| GNOME (`gnome_window.rs`) | Polls the companion Shell extension over D-Bus | PID |
| COSMIC (`cosmic_window.rs`) | COSMIC's own Wayland protocols | `app_id` |

Focus is tracked separately from visibility because a window can lose focus without
being minimized, for example after a screen lock. Clicking the tray icon then raises the
window instead of hiding it.

A bridge is skipped only if `XDG_CURRENT_DESKTOP` names a different desktop. An empty
value isn't proof of anything, as the variable may not reach a systemd user service.

### KWin scripts fail silently

`loadScript` doesn't read the file, `run` reports success even if the script throws, and
`callDBus` drops errors unless it is given a callback. The generated scripts therefore
report their own start-up and exceptions, and always pass a callback. For the rest, use
`journalctl --user | grep kwin_scripting`.

## Threading

ksni (the tray library) and zbus (D-Bus) each run their own tokio runtime. Making a
blocking call to either from *any* tokio worker thread panics with "Cannot start a
runtime from within a runtime". So:

1. Never call `zbus::blocking` from a `Handle::update` closure or a `Tray` method.
2. Never call `Handle::update` from a `#[zbus::interface]` method.
3. Never block in a `Handle::update` closure or a `Tray` method. Use a thread.

Each bridge runs on its own plain thread and receives commands over a channel. The
COSMIC bridge uses no async runtime, but its Wayland requests must still come from its
own thread, or they may never be sent.

## Finding and stopping Thunderbird

- The PID always comes from looking for the process, never from the command that was
  started: `flatpak run` can hand over to a running instance and exit at once.
- Process names vary (`thunderbird`, `thunderbird-bin`, `thunderbird-esr`), so names are
  matched by prefix.
- The search covers the whole machine, not one profile or session. **Be careful when
  running a second daemon for testing**: it can find your real Thunderbird, and will quit
  it on exit unless `quit_thunderbird_on_exit` is `false` in its config.
- The systemd units set `KillMode=process`. By default, stopping the service would also
  kill Thunderbird when the daemon had started it, whatever the user's setting.

## Native-messaging manifests

Thunderbird finds the shim through a JSON manifest. Mozilla's own Linux build doesn't
reliably read the system-wide location, so
`native-messaging/register-per-user-host.sh` writes one for the current user.
