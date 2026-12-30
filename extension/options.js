// Options page for picking which folders count towards the tray's unread
// badge/notifications. Relies on `defaultWatchedFolderIds` from
// folder-defaults.js (loaded first by options.html).

const treeEl = document.getElementById("tree");
const statusEl = document.getElementById("status");
const resetButton = document.getElementById("reset");
const closeToTrayCheckbox = document.getElementById("closeToTrayEnabled");

let accountsCache = [];
let statusTimeout;

async function renderCloseToTray() {
  const { closeToTrayEnabled } = await browser.storage.local.get("closeToTrayEnabled");
  closeToTrayCheckbox.checked = closeToTrayEnabled !== false; // default: on
}

closeToTrayCheckbox.addEventListener("change", async () => {
  await browser.storage.local.set({ closeToTrayEnabled: closeToTrayCheckbox.checked });
  showStatus("Saved.");
});

async function currentWatchedIds() {
  const { watchedFolderIds } = await browser.storage.local.get("watchedFolderIds");
  if (watchedFolderIds !== undefined) return new Set(watchedFolderIds);
  return new Set(defaultWatchedFolderIds(accountsCache));
}

async function render() {
  accountsCache = await browser.accounts.list(true);
  const watched = await currentWatchedIds();

  treeEl.innerHTML = "";
  for (const account of accountsCache) {
    const heading = document.createElement("div");
    heading.className = "account";
    heading.textContent = account.name;
    treeEl.appendChild(heading);
    renderFolder(account.rootFolder, watched, 1);
  }
}

function renderFolder(folder, watched, depth) {
  const label = document.createElement("label");
  label.className = "folder";
  label.style.paddingLeft = `${depth * 1.25}em`;

  const checkbox = document.createElement("input");
  checkbox.type = "checkbox";
  checkbox.checked = watched.has(folder.id);
  checkbox.addEventListener("change", () => toggleFolder(folder.id, checkbox.checked));

  label.appendChild(checkbox);
  label.appendChild(document.createTextNode(folder.name));
  treeEl.appendChild(label);

  for (const sub of folder.subFolders || []) {
    renderFolder(sub, watched, depth + 1);
  }
}

async function toggleFolder(folderId, checked) {
  const watched = await currentWatchedIds();
  if (checked) {
    watched.add(folderId);
  } else {
    watched.delete(folderId);
  }
  await browser.storage.local.set({ watchedFolderIds: Array.from(watched) });
  showStatus("Saved.");
}

resetButton.addEventListener("click", async () => {
  await browser.storage.local.remove("watchedFolderIds");
  showStatus("Reset to defaults.");
  render();
});

function showStatus(text) {
  statusEl.textContent = text;
  clearTimeout(statusTimeout);
  statusTimeout = setTimeout(() => {
    statusEl.textContent = "";
  }, 2000);
}

render();
renderCloseToTray();
