// Shared between background.js and options.js (both include this file
// directly via manifest.json/options.html script tags, since WebExtension
// pages can't `import` each other's modules without a bundler).
//
// Default folder selection when the user has never opened the options page:
// only Inbox-type folders across every account. Without this, summing every
// folder (including Trash/Deleted Items, which can hold a large number of
// unread-but-deleted messages) produces a badge count that looks wildly wrong
// and triggers a notification storm on first sync of an account with existing
// mail in non-inbox folders.
function defaultWatchedFolderIds(accounts) {
  const ids = [];
  const walk = (folder) => {
    if (folder.specialUse && folder.specialUse.includes("inbox")) {
      ids.push(folder.id);
    }
    for (const sub of folder.subFolders || []) {
      walk(sub);
    }
  };
  for (const account of accounts) {
    walk(account.rootFolder);
  }
  return ids;
}
