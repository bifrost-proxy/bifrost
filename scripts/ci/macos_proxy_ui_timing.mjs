// Passive observer for an already-open, unmocked Bifrost Settings page.
// Pass this function to page.evaluate(). It never clicks, issues requests or
// changes settings. Pair with a successful, owned PUT and a native readback.
export function observeSettingsEnable(timeoutMs = 120_000) {
  const selector = '[data-testid="settings-system-proxy-switch"]';
  const toggle = document.querySelector(selector);
  const ready = () =>
    document.visibilityState === "visible" &&
    toggle?.isConnected &&
    toggle.getClientRects().length > 0;
  if (
    !Number.isInteger(timeoutMs) ||
    timeoutMs < 1 ||
    timeoutMs > 300_000 ||
    !ready() ||
    !document.hasFocus() ||
    toggle.disabled ||
    toggle.getAttribute("aria-checked") !== "false"
  ) {
    throw new Error("Expected a visible, focused, inactive system proxy switch");
  }

  return new Promise((resolve, reject) => {
    let clicked, frame;
    let stable = 0;
    const timer = setTimeout(() => finish("UI timeout"), timeoutMs);
    function finish(error, end) {
      clearTimeout(timer);
      cancelAnimationFrame(frame);
      document.removeEventListener("click", onClick, true);
      document.removeEventListener("visibilitychange", onVisibility);
      if (error) reject(new Error(error));
      else resolve(Math.ceil((end - clicked) * 1000));
    }
    function onVisibility() {
      finish("UI lost foreground");
    }
    function check() {
      if (!ready()) return finish("UI detached or hidden");
      // A genuine GUI authorization sheet can temporarily take focus.
      const done =
        document.hasFocus() &&
        toggle.getAttribute("aria-checked") === "true" &&
        !toggle.disabled &&
        !toggle.classList.contains("ant-switch-loading");
      stable = done ? stable + 1 : 0;
      if (stable === 2) return finish(null, performance.now());
      frame = requestAnimationFrame(check);
    }
    function onClick(event) {
      if (!event.composedPath().includes(toggle)) return;
      if (!event.isTrusted || clicked !== undefined || !ready() || !document.hasFocus()) {
        return finish("Untrusted or duplicate UI event");
      }
      clicked = event.timeStamp;
      if (!(clicked > 0 && clicked <= performance.now())) {
        return finish("Invalid UI event clock");
      }
      frame = requestAnimationFrame(check);
    }
    document.addEventListener("click", onClick, true);
    document.addEventListener("visibilitychange", onVisibility);
  });
}
