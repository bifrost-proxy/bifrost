import type { Invoke } from "./model";

export function accepts(
  event: MessageEvent,
  source: Window | null,
  challenge: string,
) {
  return (
    !!source &&
    event.source === source &&
    event.origin === "null" &&
    event.data === challenge &&
    event.ports.length === 1
  );
}
// A private port is bound to one view for its entire lifetime. Instance,
// identity, generation and write keys are always chosen by the host.
export function bind(port: MessagePort, actions: string[], run: Invoke) {
  let active = true,
    pending = false,
    last = 0,
    next = 0;
  port.onmessage = async ({ data }) => {
    if (!active || typeof data !== "string" || data.length > 32768) return;
    let message;
    try {
      message = JSON.parse(data);
    } catch {
      return;
    }
    if (!message || typeof message !== "object") return;
    const { id, action, input } = message;
    if (!Number.isSafeInteger(id) || id <= last) return;
    last = id;
    if (
      Object.keys(message).length !== 3 ||
      !actions.includes(action) ||
      !input ||
      typeof input !== "object" ||
      Array.isArray(input) ||
      pending ||
      Date.now() < next
    ) {
      port.postMessage({ id, error: true });
      return;
    }
    next = Date.now() + 150;
    pending = true;
    try {
      const receipt = await run(action, input);
      if (active) port.postMessage({ id, receipt });
    } catch {
      if (active) port.postMessage({ id, error: true });
    } finally {
      pending = false;
    }
  };
  return () => {
    active = false;
    port.onmessage = null;
    port.close();
  };
}
