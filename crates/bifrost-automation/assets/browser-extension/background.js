const HOST_NAME = "com.bifrost.browserhost";
const KEEPALIVE_ALARM = "bifrost-native-host-keepalive";
const RECONNECT_DELAY_MS = 2000;
const MAX_TAB_EVENTS = 200;

let port = null;
let reconnectTimer = null;
const attachedTabs = new Set();
const tabEventBuffers = new Map();

function bufferTabEvent(tabId, entry) {
  let buf = tabEventBuffers.get(tabId);
  if (!buf) {
    buf = [];
    tabEventBuffers.set(tabId, buf);
  }
  if (buf.length >= MAX_TAB_EVENTS) {
    buf.shift();
  }
  buf.push(entry);
}

function connectNativeHost() {
  if (port) return;
  try {
    const nextPort = chrome.runtime.connectNative(HOST_NAME);
    port = nextPort;
    nextPort.onMessage.addListener((msg) => {
      if (port === nextPort) {
        void handleRpcMessage(nextPort, msg);
      }
    });
    nextPort.onDisconnect.addListener(() => {
      if (port !== nextPort) return;
      port = null;
      scheduleReconnect();
    });
  } catch {
    port = null;
    scheduleReconnect();
  }
}

function scheduleReconnect() {
  if (reconnectTimer !== null) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectNativeHost();
  }, RECONNECT_DELAY_MS);
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const tabId = source?.tabId;
  if (typeof tabId !== "number" || !attachedTabs.has(tabId)) return;
  const eventParams = params && typeof params === "object" ? params : {};
  let pushed = false;
  if (port) {
    try {
      port.postMessage({
        event: "cdpEvent",
        tabId,
        method,
        params: eventParams,
      });
      pushed = true;
    } catch {
      pushed = false;
    }
  }
  if (!pushed) {
    bufferTabEvent(tabId, { method, params: eventParams });
  }
});

chrome.debugger.onDetach.addListener((source) => {
  if (typeof source?.tabId === "number") {
    attachedTabs.delete(source.tabId);
    tabEventBuffers.delete(source.tabId);
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  attachedTabs.delete(tabId);
  tabEventBuffers.delete(tabId);
});

async function ensureAttached(tabId) {
  if (attachedTabs.has(tabId)) return;
  try {
    await chrome.debugger.attach({ tabId }, "1.3");
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (!msg.includes("Already attached")) {
      throw err;
    }
  }
  attachedTabs.add(tabId);
}

async function dispatchMethod(method, params) {
  switch (method) {
    case "ping":
      return { ok: true, extension: "bifrost-browser-bridge", version: "1.0.0" };
    case "getInfo":
      return {
        extension: "bifrost-browser-bridge",
        version: "1.0.0",
        userAgent: navigator.userAgent,
      };
    case "listTabs": {
      const tabs = await chrome.tabs.query({});
      return {
        tabs: tabs
          .filter((t) => typeof t.id === "number")
          .map((t) => ({
            id: String(t.id),
            type: "page",
            title: t.title || "",
            url: t.url || "",
            active: Boolean(t.active),
            windowId: t.windowId,
          })),
      };
    }
    case "createTab": {
      const url = typeof params?.url === "string" && params.url ? params.url : "about:blank";
      const created = await chrome.tabs.create({ url, active: true });
      return {
        id: String(created.id),
        type: "page",
        title: created.title || "",
        url: created.url || url,
      };
    }
    case "closeTab": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      attachedTabs.delete(tabId);
      tabEventBuffers.delete(tabId);
      await chrome.tabs.remove(tabId);
      return { closed: String(tabId) };
    }
    case "finalizeTabs": {
      const rawIds = Array.isArray(params?.tabIds) ? params.tabIds : [];
      const closed = [];
      const errors = [];
      for (const raw of rawIds) {
        const tabId = Number(raw);
        if (!Number.isInteger(tabId)) continue;
        if (attachedTabs.has(tabId)) {
          await chrome.debugger.detach({ tabId }).catch(() => {});
          attachedTabs.delete(tabId);
        }
        tabEventBuffers.delete(tabId);
        try {
          await chrome.tabs.remove(tabId);
          closed.push(String(tabId));
        } catch (err) {
          errors.push({
            tab_id: String(tabId),
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
      return { closed, errors, count: closed.length };
    }
    case "activateTab": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      const updated = await chrome.tabs.update(tabId, { active: true });
      if (typeof updated?.windowId === "number" && chrome.windows?.update) {
        await chrome.windows.update(updated.windowId, { focused: true }).catch(() => {});
      }
      return {
        activated: String(tabId),
        windowId: typeof updated?.windowId === "number" ? updated.windowId : null,
      };
    }
    case "drainEvents": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      const events = tabEventBuffers.get(tabId) || [];
      tabEventBuffers.delete(tabId);
      return { events };
    }
    case "attach": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      await ensureAttached(tabId);
      return { attached: String(tabId) };
    }
    case "detach": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      if (attachedTabs.has(tabId)) {
        await chrome.debugger.detach({ tabId }).catch(() => {});
        attachedTabs.delete(tabId);
      }
      tabEventBuffers.delete(tabId);
      return { detached: String(tabId) };
    }
    case "executeCdp": {
      const tabId = Number(params?.tabId);
      const cdpMethod = params?.method;
      const cdpParams = params?.params && typeof params.params === "object" ? params.params : {};
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      if (typeof cdpMethod !== "string" || !cdpMethod) throw new Error("missing cdp method");
      await ensureAttached(tabId);
      const result = await chrome.debugger.sendCommand({ tabId }, cdpMethod, cdpParams);
      return result ?? {};
    }
    default:
      throw new Error(`unsupported method: ${method}`);
  }
}

async function handleRpcMessage(activePort, msg) {
  if (!msg || typeof msg !== "object" || !("id" in msg) || typeof msg.method !== "string") {
    return;
  }
  try {
    const result = await dispatchMethod(msg.method, msg.params || {});
    activePort.postMessage({ jsonrpc: "2.0", id: msg.id, result });
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    activePort.postMessage({
      jsonrpc: "2.0",
      id: msg.id,
      error: { code: -32000, message },
    });
  }
}

chrome.runtime.onInstalled.addListener(() => {
  void chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 1 });
  connectNativeHost();
});

chrome.runtime.onStartup.addListener(() => {
  void chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 1 });
  connectNativeHost();
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === KEEPALIVE_ALARM) {
    connectNativeHost();
  }
});

connectNativeHost();
