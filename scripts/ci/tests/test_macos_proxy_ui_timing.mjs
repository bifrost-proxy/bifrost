import assert from "node:assert/strict";
import test from "node:test";
import { observeSettingsEnable } from "../macos_proxy_ui_timing.mjs";

// Synthetic DOM/clock contract. No browser, no native measurements.
function fixture(t) {
  const handlers = new Map();
  const frames = [];
  const toggle = {
    isConnected: true,
    checked: false,
    disabled: false,
    getAttribute: () => String(toggle.checked),
    getClientRects: () => [1],
    classList: { contains: () => false },
  };
  let focus = true;
  const original = new Map();
  for (const [key, value] of Object.entries({
    document: {
      visibilityState: "visible",
      hasFocus: () => focus,
      querySelector: () => toggle,
      addEventListener: (type, fn) => handlers.set(type, fn),
      removeEventListener: (type) => handlers.delete(type),
    },
    requestAnimationFrame: (fn) => frames.push(fn),
    cancelAnimationFrame: () => frames.splice(0),
  })) {
    original.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }
  t.after(() => {
    for (const [key, descriptor] of original) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  });
  return {
    toggle,
    handlers,
    frame: () => frames.shift()(),
    focus: (value) => (focus = value),
    click: (isTrusted = true) =>
      handlers.get("click")({
        isTrusted,
        composedPath: () => [toggle],
        timeStamp: performance.now() - 1,
      }),
  };
}

test("a loading, blurred or unstable switch cannot finish a UI sample", async (t) => {
  const f = fixture(t);
  const timing = observeSettingsEnable();
  f.click();
  f.toggle.checked = f.toggle.disabled = true;
  f.frame();
  f.toggle.disabled = false;
  f.focus(false);
  f.frame();
  f.focus(true);
  f.frame();
  f.toggle.checked = false;
  f.frame();
  f.toggle.checked = true;
  f.frame();
  assert.ok(f.handlers.has("click"));
  f.frame();
  assert.ok((await timing) > 0);
  assert.equal(f.handlers.size, 0);
});

test("reject untrusted events, second clicks and timeouts", async (t) => {
  const f = fixture(t);
  let timing = observeSettingsEnable();
  f.click(false);
  await assert.rejects(timing, /Untrusted/);
  timing = observeSettingsEnable();
  f.click();
  f.click();
  await assert.rejects(timing, /duplicate/);
  await assert.rejects(observeSettingsEnable(1), /timeout/);
  assert.equal(f.handlers.size, 0);
});
