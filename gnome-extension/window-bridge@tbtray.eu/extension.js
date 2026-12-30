// TbTray Window Bridge: a small D-Bus service that lets the tbtray daemon read
// and set a window's minimize/focus state by PID. It does nothing on its own.
// See https://github.com/tyderian1978/tbtray and daemon/src/gnome_window.rs.
//
// There is no Gio.bus_own_name call: exporting on Gio.DBus.session uses the
// connection gnome-shell already holds, so the object is reachable at the
// destination `org.gnome.Shell`.
//
// Deliberately stateless: every method looks the window up by PID, and the
// daemon polls. That leaves no listeners to clean up and nothing to go stale.

import { Extension } from 'resource:///org/gnome/shell/extensions/extension.js';
import Gio from 'gi://Gio';

const IFACE_XML = `
<node>
  <interface name="eu.tbtray.WindowBridge1">
    <method name="Ping">
      <arg type="u" direction="out" name="version"/>
    </method>
    <method name="GetState">
      <arg type="u" direction="in" name="pid"/>
      <arg type="b" direction="out" name="found"/>
      <arg type="b" direction="out" name="minimized"/>
      <arg type="b" direction="out" name="focused"/>
    </method>
    <method name="SetMinimized">
      <arg type="u" direction="in" name="pid"/>
      <arg type="b" direction="in" name="minimized"/>
    </method>
    <method name="Activate">
      <arg type="u" direction="in" name="pid"/>
    </method>
  </interface>
</node>`;

// Bumped only on a breaking change to the interface above -- lets the
// daemon notice a stale-cached/mismatched extension via Ping's reply
// rather than failing confusingly deep inside a GetState/SetMinimized call.
const PROTOCOL_VERSION = 1;
const OBJECT_PATH = '/eu/tbtray/WindowBridge';

export default class TbTrayWindowBridge extends Extension {
    enable() {
        this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE_XML, this);
        this._dbus.export(Gio.DBus.session, OBJECT_PATH);
    }

    disable() {
        this._dbus.flush();
        this._dbus.unexport();
        this._dbus = null;
    }

    // --- D-Bus-exposed methods below; names must match IFACE_XML exactly ---

    Ping() {
        return PROTOCOL_VERSION;
    }

    GetState(pid) {
        const win = this._findByPid(pid);
        if (!win) return [false, false, false];
        return [true, win.minimized, win.has_focus()];
    }

    SetMinimized(pid, minimized) {
        const win = this._findByPid(pid);
        if (!win) return;
        if (minimized) win.minimize();
        else win.unminimize();
    }

    Activate(pid) {
        const win = this._findByPid(pid);
        if (!win) return;
        // global.get_current_time(), never a literal 0: Mutter's
        // meta_window_activate_full() computes allow_workspace_switch from
        // (timestamp != 0) *before* substituting a real timestamp for a
        // zero one, so a window on an inactive workspace would only get
        // flagged "demands attention" instead of actually being
        // raised/focused if this passed 0.
        win.activate(global.get_current_time());
    }

    // If the process has several top-level windows (e.g. a compose window), the
    // first one listed is used. get_pid() returns 0 for "unknown", which must
    // never match.
    _findByPid(pid) {
        if (!pid) return null;
        return global.display.list_all_windows().find(w => w.get_pid() === pid) ?? null;
    }
}
