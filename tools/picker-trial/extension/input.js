(function start() {
  if (globalThis.velocityTrial) return;
  globalThis.velocityTrial = true;
  if (document.hidden) {
    document.addEventListener('visibilitychange', () => {
      globalThis.velocityTrial = false;
      start();
    }, {once:true});
    return;
  }
  const port = chrome.runtime.connect();
  let until = 0, pending = null;
  function poll() {
    if (document.hidden && !pending) {
      port.disconnect();
      cleanup();
      start();
    } else if (!pending) port.postMessage('mode');
  }
  function intercept(event) {
    const el = event.target;
    if (!event.isTrusted || event.defaultPrevented || performance.now() >= until ||
        !(el instanceof HTMLInputElement) || el.type !== 'file' || el.disabled ||
        el.multiple || el.webkitdirectory || el.accept || !navigator.userActivation.isActive) return;
    event.preventDefault();
    if (pending) return;
    pending = el;
    port.postMessage('pick');
  }
  port.onMessage.addListener(message => {
    if ('enabled' in message) {
      until = message.enabled ? performance.now() + 900 : 0;
      return;
    }
    const el = pending;
    pending = null;
    poll();
    if (!el?.isConnected || el.type !== 'file' || el.disabled || el.multiple ||
        el.webkitdirectory || el.accept) return;
    if (!message.file?.name) {
      el.dispatchEvent(new Event('cancel',{bubbles:true}));
      return;
    }
    const transfer = new DataTransfer();
    transfer.items.add(new File([Uint8Array.from(message.file.bytes)],message.file.name));
    el.files = transfer.files;
    el.dispatchEvent(new Event('input',{bubbles:true,composed:true}));
    el.dispatchEvent(new Event('change',{bubbles:true}));
  });
  const timer = setInterval(poll, 350);
  function cleanup() {
    clearInterval(timer);
    window.removeEventListener('click',intercept,true);
    document.removeEventListener('visibilitychange',poll);
    globalThis.velocityTrial = false;
  }
  port.onDisconnect.addListener(cleanup);
  window.addEventListener('click',intercept,true);
  document.addEventListener('visibilitychange',poll);
  poll();
})();
