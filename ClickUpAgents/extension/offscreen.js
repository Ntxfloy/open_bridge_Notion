'use strict';
// Lightweight keepalive ping so Chrome MV3 does not terminate the Service Worker
// after 30s idle while ClickUp Agents background orchestration is enabled.
setInterval(() => {
  try {
    chrome.runtime.sendMessage({ type: 'cua:keepalive' }).catch(() => {});
  } catch { /* ignore */ }
}, 20000);
