// tbtray companion extension -- bridges Thunderbird mail state to the tbtray
// native daemon over `runtime.connectNative`, and carries out window
// show/hide/focus commands via the privileged `windowControl` Experiment API
// (the close-to-tray intercept itself lives entirely in that Experiment; this
// script never needs to know about it beyond calling show()/hide()/isVisible()).
//
// This is an MV3 event page: it can be unloaded and woken again by Thunderbird
// between events, so anything that must survive that (the pause state, the
// watched-folder selection) is kept in `storage.local`, never only in a JS
// variable -- except `watchedFolderIdsCache`/`unreadByFolder`, which are cheap
// to recompute from storage/the folder tree and don't need to survive a wake.

const NATIVE_HOST = "com.tbtray.shim";
const PROTOCOL_VERSION = 1;
const RECOMPUTE_ALARM = "tbtray-recompute";

let port = null;
let reconnectDelayMs = 1000;

// MailFolderId (a plain string) -> that folder's last known unread count, so
// `onFolderInfoChanged` deltas can be summed into a running total without
// re-walking every folder on every single change. Only ever holds entries for
// currently-watched folders (see getWatchedFolderIds).
const unreadByFolder = new Map();

// Cache of the resolved watched-folder-id Set, so onFolderInfoChanged/
// onNewMailReceived (which can fire frequently) don't need an async
// storage.local + accounts.list round-trip on every single event.
// Invalidated by the storage.onChanged listener below.
let watchedFolderIdsCache = null;

function connect() {
  try {
    port = browser.runtime.connectNative(NATIVE_HOST);
  } catch (e) {
    console.error("tbtray: connectNative failed", e);
    scheduleReconnect();
    return;
  }
  reconnectDelayMs = 1000;
  port.onMessage.addListener(onDaemonMessage);
  port.onDisconnect.addListener(() => {
    if (browser.runtime.lastError) {
      console.warn("tbtray: native port disconnected:", browser.runtime.lastError.message);
    }
    port = null;
    // Without this, close-to-tray would keep hiding the window even with no
    // daemon around to bring it back -- see setDaemonConnected in the
    // Experiment API for why that's a real trap, not just a cosmetic issue.
    browser.windowControl.setDaemonConnected(false);
    scheduleReconnect();
  });
  send({ type: "Hello", protocol_version: PROTOCOL_VERSION });
}

function scheduleReconnect() {
  setTimeout(connect, reconnectDelayMs);
  reconnectDelayMs = Math.min(reconnectDelayMs * 2, 30_000);
}

function send(msg) {
  if (!port) return;
  try {
    port.postMessage(msg);
  } catch (e) {
    console.warn("tbtray: failed to send to daemon", e);
  }
}

async function onDaemonMessage(msg) {
  switch (msg.type) {
    case "Welcome":
      // A real round-trip just completed, not merely a port object existing
      // -- this is the signal close-to-tray needs to know it's safe to hide
      // the window (see setDaemonConnected in the Experiment API).
      await browser.windowControl.setDaemonConnected(true);
      await browser.storage.local.set({ pause: msg.pause });
      break;
    case "PauseChanged":
      await browser.storage.local.set({ pause: msg.pause });
      break;
    case "WindowCommand":
      if (msg.action === "Show") await browser.windowControl.show();
      else if (msg.action === "Hide") await browser.windowControl.hide();
      // Always report the result, even when the command changed nothing and
      // onVisibilityChanged therefore had nothing new to say.
      send({ type: "VisibilityState", visible: await browser.windowControl.isVisible() });
      break;
    case "QueryVisibility": {
      const visible = await browser.windowControl.isVisible();
      send({ type: "VisibilityState", visible });
      break;
    }
    default:
      console.warn("tbtray: unknown message from daemon", msg);
  }
}

// Returns the Set of folder IDs whose unread count/new-mail should count
// towards the tray badge and notifications. Configured via the extension's
// options page (Add-ons and Themes -> tbtray bridge -> Preferences); defaults
// to Inbox-type folders across every account if never configured.
async function getWatchedFolderIds() {
  if (watchedFolderIdsCache) return watchedFolderIdsCache;
  const { watchedFolderIds } = await browser.storage.local.get("watchedFolderIds");
  if (watchedFolderIds !== undefined) {
    watchedFolderIdsCache = new Set(watchedFolderIds);
  } else {
    const accounts = await browser.accounts.list(true);
    watchedFolderIdsCache = new Set(defaultWatchedFolderIds(accounts));
  }
  return watchedFolderIdsCache;
}

browser.storage.onChanged.addListener((changes, area) => {
  if (area !== "local") return;
  if (changes.watchedFolderIds) {
    // No newValue means the options page reset the selection. Clear the cache so
    // the defaults are worked out again; an empty Set would watch no folders.
    const { newValue } = changes.watchedFolderIds;
    watchedFolderIdsCache = newValue ? new Set(newValue) : null;
    recomputeAll();
    send({
      type: "SettingChanged",
      message: newValue
        ? `watched folders changed (${newValue.length} folder(s) watched)`
        : "watched folders reset to defaults",
    });
  }
  if (changes.closeToTrayEnabled) {
    const enabled = changes.closeToTrayEnabled.newValue !== false;
    browser.windowControl.setCloseToTrayEnabled(enabled);
    send({ type: "SettingChanged", message: `closeToTrayEnabled changed to ${enabled}` });
  }
});

// Defaults to enabled -- this is the project's core feature; the options page
// lets it be turned off live, no restart needed.
async function syncCloseToTrayEnabled() {
  const { closeToTrayEnabled } = await browser.storage.local.get("closeToTrayEnabled");
  await browser.windowControl.setCloseToTrayEnabled(closeToTrayEnabled !== false);
}

async function walkFolderTree(folder, watched) {
  if (watched.has(folder.id)) {
    // One folder failing (e.g. not fully initialized yet, right at Thunderbird
    // startup) shouldn't abort the whole walk and leave every other folder's
    // count stuck at whatever it was before -- log and treat it as
    // "unchanged this round" instead of throwing.
    try {
      const info = await browser.folders.getFolderInfo(folder.id);
      unreadByFolder.set(folder.id, info.unreadMessageCount || 0);
    } catch (e) {
      console.warn("tbtray: getFolderInfo failed for", folder.id, e);
    }
  } else {
    unreadByFolder.delete(folder.id);
  }
  for (const sub of folder.subFolders || []) {
    await walkFolderTree(sub, watched);
  }
}

async function recomputeAll() {
  try {
    const watched = await getWatchedFolderIds();
    unreadByFolder.clear();
    const accounts = await browser.accounts.list(true); // true = include full subFolders tree
    for (const account of accounts) {
      await walkFolderTree(account.rootFolder, watched);
    }
    pushUnreadTotal();
  } catch (e) {
    // Otherwise a failure here (e.g. accounts.list() erroring during early
    // startup, before Thunderbird has finished initializing its folder tree)
    // silently drops the whole recompute with no visible symptom beyond the
    // badge just never updating -- until the next 15-minute alarm tick.
    console.warn("tbtray: recomputeAll failed", e);
  }
}

function pushUnreadTotal() {
  let total = 0;
  for (const count of unreadByFolder.values()) total += count;
  send({ type: "UnreadCount", total });
}

function isPaused(pause) {
  if (!pause || pause.type === "Active") return false;
  if (pause.type === "PausedIndefinitely") return true;
  if (pause.type === "PausedUntil") return Date.now() < pause.epoch_ms;
  return false;
}

browser.folders.onFolderInfoChanged.addListener(async (folder, info) => {
  const watched = await getWatchedFolderIds();
  if (!watched.has(folder.id)) return;
  unreadByFolder.set(folder.id, info.unreadMessageCount || 0);
  pushUnreadTotal();
});

// `true` (monitorAllFolders) so every folder's new-mail events reach us --
// otherwise Thunderbird would pre-filter to inbox-type folders only, and a
// user-configured non-inbox watched folder would never trigger a notification
// at all. The watched-folder check below is what actually decides whether any
// individual folder counts, including excluding Trash/Deleted Items by default.
browser.messages.onNewMailReceived.addListener(async (folder, messageList) => {
  const watched = await getWatchedFolderIds();
  if (folder && !watched.has(folder.id)) return;

  const count = messageList.messages.length;
  send({ type: "NewMail", folder_name: folder ? folder.name : "", message_count: count });

  const { pause } = await browser.storage.local.get("pause");
  if (isPaused(pause)) return;

  await browser.notifications.create(`tbtray-new-mail-${Date.now()}`, {
    type: "basic",
    iconUrl: browser.runtime.getURL("icons/icon-96.png"),
    title: count === 1 ? "New message" : `${count} new messages`,
    message: folder ? `In ${folder.name}` : "",
  });
}, true);

// Safety net: MV3 event pages can idle out and miss events while asleep, so a
// periodic full recompute corrects any drift instead of trusting the
// incremental onFolderInfoChanged deltas forever.
browser.alarms.create(RECOMPUTE_ALARM, { periodInMinutes: 15 });
browser.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === RECOMPUTE_ALARM) recomputeAll();
});

// Keeps the daemon's idea of "is Thunderbird visible" in sync in real time --
// without this, closing to tray (which happens entirely in the privileged
// Experiment API, with no message-passing of its own) would leave the daemon
// still believing whatever visibility it last knew about, and the tray's
// Show/Hide label and behavior would go stale until something else happened
// to trigger a QueryVisibility round-trip.
browser.windowControl.onVisibilityChanged.addListener((visible) => {
  send({ type: "VisibilityState", visible });
});

connect();
recomputeAll();
// A second attempt shortly after startup, in case the first one ran before
// Thunderbird had fully finished initializing accounts/folders (plausible
// right after Thunderbird itself starts, since the background page can load
// early in that sequence) -- cheap insurance against a bad first read
// otherwise sitting there uncorrected until the 15-minute alarm.
setTimeout(recomputeAll, 10_000);
browser.windowControl.setBiffAlertPref(false);
syncCloseToTrayEnabled();
