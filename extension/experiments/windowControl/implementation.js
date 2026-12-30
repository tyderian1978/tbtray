"use strict";

// Privileged half of the TbTray Bridge extension: close-to-tray and show/hide.
//
// The close handling in hookWindow() is adapted from "Close to Tray" by Lachcim
// (https://github.com/Lachcim/thunderbird-close-to-tray), licensed under the
// Mozilla Public License, v. 2.0. A copy of the MPL is in LICENSES/MPL-2.0.txt
// and at https://mozilla.org/MPL/2.0/. See THIRD-PARTY-NOTICES.md.
//
// Why an Experiment API: no public WebExtension API can intercept or cancel a
// window close (`windows.onRemoved` fires afterwards), and Wayland has no
// cross-compositor protocol that lets one process minimize another's window. A
// window managing itself works on every desktop.
//
// Things to know before changing this file:
//
// - Closing the *last* window with the titlebar X does not dispatch a cancelable
//   "close" event (Mozilla bug 1273218), so the window's `close` method is
//   overridden as well as listening for the event.
//
// - Visibility is tracked in `hiddenWindows`, updated only by hideWindow() and
//   showWindow(). Don't replace this with `win.windowState`: Wayland never
//   confirms a minimize back to the client, so the property can stay at
//   STATE_NORMAL. Don't infer it from `sizemodechange` either: that also fires
//   for maximize and fullscreen changes. Betterbird's native tray code keeps its
//   own list of hidden windows for the same reason.
//
//   The cost is that changes made outside the tray (taskbar, alt-tab) aren't
//   seen here. The daemon's KDE, COSMIC and GNOME bridges cover that gap.
//
// - Hiding is a plain minimize(). Setting `nsIBaseWindow.visibility = false`
//   would also remove the taskbar entry, but it couldn't be reliably undone.
//
// - The daemon can ask for visibility before any window has been hooked, so the
//   find*Window() helpers look for unhooked windows first. Otherwise "nothing
//   hooked yet" would be reported as "hidden".

var windowControl = class extends ExtensionCommon.ExtensionAPI {
  constructor(...args) {
    super(...args);
    this.hookedWindows = new Set();
    this.originalCloseByWindow = new WeakMap();
    this.closeHandlerByWindow = new WeakMap();
    this.originalBiffAlertPref = null;
    // Windows we have hidden. See the header comment for why this is tracked
    // explicitly.
    this.hiddenWindows = new WeakSet();
    // Notifies background.js whenever *we* change visibility (hideWindow(),
    // showWindow(), or the close-to-tray intercept calling hideWindow()) --
    // background.js relays this to the daemon so the tray's Show/Hide label
    // stays in sync for anything driven through this extension.
    this.emitter = new ExtensionCommon.EventEmitter();
    // Defaults to on: this is the project's core feature. The options page
    // can turn it off live (no restart needed) for anyone who'd rather it not
    // intercept the close button on their setup.
    this.closeToTrayEnabled = true;
    // Defaults to false (assume no daemon until background.js proves
    // otherwise via a real handshake) -- see setDaemonConnected below for why
    // this matters: without it, closing the window still hides instead of
    // quitting even when no tray daemon is running to bring it back, leaving
    // Thunderbird stuck invisible-but-running with no way to recover it short
    // of killing the process.
    this.daemonConnected = false;

    // Hook every mail:3pane window that already exists right now (the common
    // case: the extension is installed/enabled, or Thunderbird restarts,
    // while a window is already open).
    this.hookAnyUnhookedWindows();

    // And hook any opened later (covers the extension's background page
    // finishing initialization before the main window has -- e.g. right after
    // Thunderbird itself starts up).
    this.windowMediatorListener = {
      onOpenWindow: (xulWindow) => {
        const win = xulWindow
          .QueryInterface(Ci.nsIInterfaceRequestor)
          .getInterface(Ci.nsIDOMWindow);
        win.addEventListener(
          "load",
          () => {
            if (win.document.documentElement.getAttribute("windowtype") === "mail:3pane") {
              this.hookWindow(win);
            }
          },
          { once: true }
        );
      },
      onCloseWindow() {},
    };
    Services.wm.addListener(this.windowMediatorListener);
  }

  hookWindow(win) {
    if (this.hookedWindows.has(win)) {
      return;
    }
    this.hookedWindows.add(win);

    const handleClose = (event) => {
      if (!this.closeToTrayEnabled || !this.daemonConnected) {
        // Disabled via the options page, or no tray daemon is actually
        // connected right now: let this specific close request through
        // unmodified rather than hide a window nothing can bring back. The
        // override stays in place so a later daemon connection (or
        // re-enabling via the options page) works without re-registering.
        this.originalCloseByWindow.get(win)?.();
        return;
      }
      if (this.hookedWindows.size > 1) {
        // Not the last mail window open -- close this one normally rather
        // than hiding the whole app to tray.
        this.unhookWindow(win);
        win.close();
        return;
      }
      event?.preventDefault();
      this.hideWindow(win);
    };

    // Both halves matter: addEventListener covers close paths that do
    // dispatch a real "close" event (e.g. a taskbar's own close action);
    // overriding the method covers the X-button-on-last-window path, which
    // per bug 1273218 does not dispatch that event at all.
    this.originalCloseByWindow.set(win, win.close.bind(win));
    this.closeHandlerByWindow.set(win, handleClose);
    win.addEventListener("close", handleClose);
    win.close = handleClose;
  }

  unhookWindow(win) {
    this.hookedWindows.delete(win);
    const closeHandler = this.closeHandlerByWindow.get(win);
    const original = this.originalCloseByWindow.get(win);
    if (closeHandler) win.removeEventListener("close", closeHandler);
    if (original) win.close = original;
  }

  mainWindow() {
    return Services.wm.getMostRecentWindow("mail:3pane");
  }

  // Prefer these over `mainWindow()`: `getMostRecentWindow` is based on focus
  // history and isn't guaranteed to return a window that has been minimized.
  findHiddenWindow() {
    this.hookAnyUnhookedWindows();
    for (const win of this.hookedWindows) {
      if (this.hiddenWindows.has(win)) return win;
    }
    return null;
  }

  findVisibleWindow() {
    this.hookAnyUnhookedWindows();
    for (const win of this.hookedWindows) {
      if (!this.hiddenWindows.has(win)) return win;
    }
    return null;
  }

  // Idempotent, so it is safe to call on every visibility query. See the header
  // comment for the startup race this avoids.
  hookAnyUnhookedWindows() {
    const existing = Services.wm.getEnumerator("mail:3pane");
    while (existing.hasMoreElements()) {
      this.hookWindow(existing.getNext());
    }
  }

  hideWindow(win) {
    if (!win) return;
    this.hiddenWindows.add(win);
    win.minimize();
    this.emitter.emit("visibilitychange", false);
  }

  showWindow(win) {
    if (!win) return;
    this.hiddenWindows.delete(win);
    // Always call restore() instead of checking `windowState` first: it is a
    // no-op on a normal window, and that value isn't reliable here.
    win.restore();
    win.focus();
    this.emitter.emit("visibilitychange", true);
  }

  getAPI(context) {
    return {
      windowControl: {
        onVisibilityChanged: new ExtensionCommon.EventManager({
          context,
          name: "windowControl.onVisibilityChanged",
          register: (fire) => {
            const listener = (_event, visible) => fire.async(visible);
            this.emitter.on("visibilitychange", listener);
            return () => this.emitter.off("visibilitychange", listener);
          },
        }).api(),

        setCloseToTrayEnabled: (enabled) => {
          this.closeToTrayEnabled = enabled;
        },

        setDaemonConnected: (connected) => {
          this.daemonConnected = connected;
        },

        show: async () => this.showWindow(this.findHiddenWindow() ?? this.mainWindow()),

        hide: async () => this.hideWindow(this.findVisibleWindow() ?? this.mainWindow()),

        isVisible: async () => this.findVisibleWindow() !== null,

        setBiffAlertPref: (enabled) => {
          if (this.originalBiffAlertPref === null) {
            this.originalBiffAlertPref = Services.prefs.getBoolPref("mail.biff.show_alert", true);
          }
          Services.prefs.setBoolPref("mail.biff.show_alert", enabled);
        },
      },
    };
  }

  onShutdown(isAppShutdown) {
    if (isAppShutdown) {
      return; // the whole process is exiting anyway
    }
    Services.wm.removeListener(this.windowMediatorListener);
    for (const win of this.hookedWindows) {
      this.unhookWindow(win);
    }
    if (this.originalBiffAlertPref !== null) {
      Services.prefs.setBoolPref("mail.biff.show_alert", this.originalBiffAlertPref);
    }
  }
};
