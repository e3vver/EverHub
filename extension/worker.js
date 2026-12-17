chrome.downloads.onDeterminingFilename.addListener((item, suggest) => {
  const name = item.filename.split(/[\\/]/).pop();
  let sent = false;
  function finish(result) {
    if (sent) return;
    sent = true;
    if (result?.dir) suggest({ filename: result.dir + "/" + name, conflictAction: "uniquify" });
    else suggest();
  }
  setTimeout(finish, 1800);
  chrome.runtime.sendNativeMessage("app.everhub", { name }, result => {
    if (chrome.runtime.lastError) finish();
    else finish(result);
  });
  return true;
});
