const HOST_NAME = "com.bifrost.browserhost";
const KEEPALIVE_ALARM = "bifrost-native-host-keepalive";
const ATTACHED_TABS_STORAGE_KEY = "bifrost_attached_tabs";
const RECONNECT_DELAY_MS = 2000;
const MAX_TAB_EVENTS = 200;

let port = null;
let reconnectTimer = null;
const attachedTabs = new Set();
const explicitlyDetachedTabs = new Set();
const tabEventBuffers = new Map();

function persistAttachedTabs() {
  if (!chrome.storage?.session?.set) return;
  void chrome.storage.session
    .set({ [ATTACHED_TABS_STORAGE_KEY]: [...attachedTabs] })
    .catch(() => {});
}

async function hydrateAttachedTabs() {
  try {
    if (chrome.storage?.session?.get) {
      const stored = await chrome.storage.session.get(ATTACHED_TABS_STORAGE_KEY);
      const ids = stored?.[ATTACHED_TABS_STORAGE_KEY];
      if (Array.isArray(ids)) {
        for (const raw of ids) {
          const tabId = Number(raw);
          if (Number.isInteger(tabId) && !explicitlyDetachedTabs.has(tabId)) {
            attachedTabs.add(tabId);
          }
        }
      }
    }
  } catch {
    // Ignore storage read errors in restricted contexts.
  }
  try {
    if (typeof chrome.debugger?.getTargets === "function") {
      const targets = await chrome.debugger.getTargets();
      if (Array.isArray(targets)) {
        for (const target of targets) {
          if (
            target?.attached &&
            typeof target.tabId === "number" &&
            !explicitlyDetachedTabs.has(target.tabId)
          ) {
            attachedTabs.add(target.tabId);
          }
        }
      }
    }
  } catch {
    // Ignore debugger target enumeration errors.
  }
  persistAttachedTabs();
}

const attachedTabsReady = hydrateAttachedTabs();

function markTabAttached(tabId) {
  explicitlyDetachedTabs.delete(tabId);
  if (!attachedTabs.has(tabId)) {
    attachedTabs.add(tabId);
    persistAttachedTabs();
  }
}

function markTabDetached(tabId) {
  explicitlyDetachedTabs.add(tabId);
  const changed = attachedTabs.delete(tabId);
  tabEventBuffers.delete(tabId);
  if (changed) {
    persistAttachedTabs();
  }
}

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
  if (typeof tabId !== "number") return;
  if (!attachedTabs.has(tabId)) {
    if (explicitlyDetachedTabs.has(tabId)) return;
    // Chrome only dispatches onEvent to the extension currently attached to this tab.
    // Re-register after MV3 Service Worker idle wakeup so events are never silently dropped.
    markTabAttached(tabId);
  }
  if (!port) {
    connectNativeHost();
  }
  const eventParams = params && typeof params === "object" ? params : {};
  const sessionId =
    typeof source?.sessionId === "string" && source.sessionId ? source.sessionId : undefined;
  let pushed = false;
  if (port) {
    try {
      const payload = {
        event: "cdpEvent",
        tabId,
        method,
        params: eventParams,
      };
      if (sessionId) {
        payload.sessionId = sessionId;
      }
      port.postMessage(payload);
      pushed = true;
    } catch {
      pushed = false;
    }
  }
  if (!pushed) {
    const entry = sessionId
      ? { method, params: eventParams, sessionId }
      : { method, params: eventParams };
    bufferTabEvent(tabId, entry);
  }
});

chrome.debugger.onDetach.addListener((source) => {
  if (typeof source?.tabId === "number") {
    markTabDetached(source.tabId);
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  markTabDetached(tabId);
});

async function ensureAttached(tabId) {
  await attachedTabsReady;
  explicitlyDetachedTabs.delete(tabId);
  if (attachedTabs.has(tabId)) return;
  try {
    await chrome.debugger.attach({ tabId }, "1.3");
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (!msg.includes("Already attached")) {
      throw err;
    }
  }
  markTabAttached(tabId);
}

async function dispatchMethod(method, params) {
  await attachedTabsReady;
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
      const active = typeof params?.active === "boolean" ? params.active : false;
      const created = await chrome.tabs.create({ url, active });
      return {
        id: String(created.id),
        type: "page",
        title: created.title || "",
        url: created.url || url,
        active: Boolean(created.active),
      };
    }
    case "closeTab": {
      const tabId = Number(params?.tabId);
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      markTabDetached(tabId);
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
        }
        markTabDetached(tabId);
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
      }
      markTabDetached(tabId);
      return { detached: String(tabId) };
    }
    case "executeCdp": {
      const tabId = Number(params?.tabId);
      const cdpMethod = params?.method;
      const cdpParams = params?.params && typeof params.params === "object" ? params.params : {};
      const sessionId =
        typeof params?.sessionId === "string" && params.sessionId ? params.sessionId : null;
      if (!Number.isInteger(tabId)) throw new Error("invalid tabId");
      if (typeof cdpMethod !== "string" || !cdpMethod) throw new Error("missing cdp method");
      await ensureAttached(tabId);
      const target = sessionId ? { tabId, sessionId } : { tabId };
      const result = await chrome.debugger.sendCommand(target, cdpMethod, cdpParams);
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
