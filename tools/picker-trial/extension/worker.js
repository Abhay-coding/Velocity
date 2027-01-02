async function enable(tab) {
  const url = new URL(tab.url);
  if (url.protocol !== 'https:' && url.hostname !== '127.0.0.1') return;
  const pattern = url.protocol + '//' + url.hostname + '/*';
  if (url.protocol === 'https:' && !await chrome.permissions.request({origins:[pattern]})) return;
  const existing = await chrome.scripting.getRegisteredContentScripts();
  if (!existing.some(s => s.matches.includes(pattern))) {
    await chrome.scripting.registerContentScripts([{
      id:'velocity-' + crypto.randomUUID(), matches:[pattern], js:['input.js'], runAt:'document_start'
    }]);
  }
  const tabs = await chrome.tabs.query({url:pattern});
  await Promise.allSettled(tabs.map(t => chrome.scripting.executeScript({
    target:{tabId:t.id},files:['input.js']
  })));
}
chrome.action.onClicked.addListener(enable);
chrome.runtime.onConnect.addListener(port => {
  const {tab,frameId,origin} = port.sender;
  if (!tab || frameId !== 0 || !origin ||
      !(origin.startsWith('https://') || /^http:\/\/127\.0\.0\.1:\d+$/.test(origin))) {
    port.disconnect();
    return;
  }
  const host = chrome.runtime.connectNative('com.velocity.workspace_trial');
  let busy = false;
  host.onMessage.addListener(message => {
    busy = false;
    port.postMessage(message);
  });
  host.onDisconnect.addListener(() => {
    if (chrome.runtime.lastError) console.warn(chrome.runtime.lastError.message);
    port.disconnect();
  });
  port.onDisconnect.addListener(() => host.disconnect());
  port.onMessage.addListener(op => {
    if (op !== 'mode' && op !== 'pick') return;
    if (busy && op === 'mode') return;
    busy = true;
    host.postMessage({op, origin});
  });
});
