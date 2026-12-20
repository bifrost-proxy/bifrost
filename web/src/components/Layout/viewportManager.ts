import { useSyncExternalStore } from "react";

export const VIEWPORT_SCALE_EPSILON = 0.02;
export const KEYBOARD_MIN_INSET_PX = 80;
const MAX_TIMELINE_ENTRIES = 60;
const SETTLE_DELAYS_MS = [120, 320];

export interface SafeAreaInsets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export interface VisualViewportSnapshot {
  width?: number;
  height: number;
  offsetTop: number;
  offsetLeft?: number;
  scale: number;
}

export interface ViewportState {
  layoutWidth: number;
  layoutHeight: number;
  visibleWidth: number;
  visibleHeight: number;
  visibleBottom: number;
  top: number;
  bottom: number;
  left: number;
  right: number;
  scale: number;
  zoomed: boolean;
  valid: boolean;
  keyboardOpen: boolean;
  safeArea: SafeAreaInsets;
  effectiveSafeArea: SafeAreaInsets;
}

export interface ViewportTimelineEntry {
  timestamp: number;
  event: string;
  innerWidth: number;
  innerHeight: number;
  clientWidth: number;
  clientHeight: number;
  visualViewport: {
    width: number;
    height: number;
    offsetTop: number;
    offsetLeft: number;
    scale: number;
  } | null;
  safeArea: SafeAreaInsets;
  effectiveSafeArea: SafeAreaInsets;
  keyboardOpen: boolean;
  zoomed: boolean;
  activeTag: string | null;
  windowScrollY: number;
}

export interface ComputeViewportInput {
  layoutWidth: number;
  layoutHeight: number;
  visualViewport: VisualViewportSnapshot | null | undefined;
  safeArea?: Partial<SafeAreaInsets>;
}

const ZERO_SAFE_AREA: SafeAreaInsets = {
  top: 0,
  right: 0,
  bottom: 0,
  left: 0,
};

function finiteNonNegative(value: number | undefined): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    return 0;
  }
  return value;
}

function normalizeSafeArea(input?: Partial<SafeAreaInsets>): SafeAreaInsets {
  if (!input) return { ...ZERO_SAFE_AREA };
  return {
    top: finiteNonNegative(input.top),
    right: finiteNonNegative(input.right),
    bottom: finiteNonNegative(input.bottom),
    left: finiteNonNegative(input.left),
  };
}

export function isUnzoomedScale(scale: number): boolean {
  return (
    Number.isFinite(scale) && Math.abs(scale - 1) <= VIEWPORT_SCALE_EPSILON
  );
}

export function computeViewportState(
  input: ComputeViewportInput,
): ViewportState {
  const layoutWidth = finiteNonNegative(input.layoutWidth);
  const layoutHeight = finiteNonNegative(input.layoutHeight);
  const safeArea = normalizeSafeArea(input.safeArea);
  const visual = input.visualViewport;

  if (!visual) {
    return {
      layoutWidth,
      layoutHeight,
      visibleWidth: layoutWidth,
      visibleHeight: layoutHeight,
      visibleBottom: layoutHeight,
      top: 0,
      bottom: 0,
      left: 0,
      right: 0,
      scale: 1,
      zoomed: false,
      valid: layoutHeight > 0,
      keyboardOpen: false,
      safeArea,
      effectiveSafeArea: { ...safeArea },
    };
  }

  if (
    !Number.isFinite(visual.height) ||
    visual.height <= 0 ||
    !Number.isFinite(visual.scale) ||
    visual.scale <= 0
  ) {
    return {
      layoutWidth,
      layoutHeight,
      visibleWidth: layoutWidth,
      visibleHeight: layoutHeight,
      visibleBottom: layoutHeight,
      top: 0,
      bottom: 0,
      left: 0,
      right: 0,
      scale: Number.isFinite(visual.scale) && visual.scale > 0 ? visual.scale : 1,
      zoomed: false,
      valid: false,
      keyboardOpen: false,
      safeArea,
      effectiveSafeArea: { ...safeArea },
    };
  }

  if (!isUnzoomedScale(visual.scale)) {
    return {
      layoutWidth,
      layoutHeight,
      visibleWidth: layoutWidth,
      visibleHeight: layoutHeight,
      visibleBottom: layoutHeight,
      top: 0,
      bottom: 0,
      left: 0,
      right: 0,
      scale: visual.scale,
      zoomed: true,
      valid: true,
      keyboardOpen: false,
      safeArea,
      effectiveSafeArea: { ...safeArea },
    };
  }

  const effectiveLayoutHeight = Math.max(layoutHeight, visual.height);
  const visibleHeight = Math.min(effectiveLayoutHeight, visual.height);
  const rawOffsetTop = Number.isFinite(visual.offsetTop) ? visual.offsetTop : 0;
  const top = Math.max(
    0,
    Math.min(rawOffsetTop, effectiveLayoutHeight - visibleHeight),
  );
  const bottom = Math.max(0, effectiveLayoutHeight - visibleHeight - top);
  const visibleBottom = top + visibleHeight;

  const rawWidth =
    typeof visual.width === "number" &&
    Number.isFinite(visual.width) &&
    visual.width > 0
      ? visual.width
      : layoutWidth;
  const effectiveLayoutWidth = Math.max(layoutWidth, rawWidth);
  const visibleWidth = Math.min(effectiveLayoutWidth, rawWidth);
  const rawOffsetLeft =
    typeof visual.offsetLeft === "number" && Number.isFinite(visual.offsetLeft)
      ? visual.offsetLeft
      : 0;
  const left = Math.max(
    0,
    Math.min(rawOffsetLeft, effectiveLayoutWidth - visibleWidth),
  );
  const right = Math.max(0, effectiveLayoutWidth - visibleWidth - left);

  const keyboardOpen = bottom >= KEYBOARD_MIN_INSET_PX;
  const effectiveSafeArea: SafeAreaInsets = {
    top: safeArea.top,
    right: safeArea.right,
    bottom: keyboardOpen ? 0 : safeArea.bottom,
    left: safeArea.left,
  };

  return {
    layoutWidth: effectiveLayoutWidth,
    layoutHeight: effectiveLayoutHeight,
    visibleWidth,
    visibleHeight,
    visibleBottom,
    top,
    bottom,
    left,
    right,
    scale: visual.scale,
    zoomed: false,
    valid: true,
    keyboardOpen,
    safeArea,
    effectiveSafeArea,
  };
}

const DEFAULT_STATE: ViewportState = computeViewportState({
  layoutWidth: 0,
  layoutHeight: 0,
  visualViewport: null,
});

let currentState: ViewportState = DEFAULT_STATE;
const listeners = new Set<() => void>();
const timeline: ViewportTimelineEntry[] = [];
let installCount = 0;
let teardownActive: (() => void) | null = null;
let safeAreaProbe: HTMLDivElement | null = null;

function safeAreaEquals(a: SafeAreaInsets, b: SafeAreaInsets): boolean {
  return (
    a.top === b.top &&
    a.right === b.right &&
    a.bottom === b.bottom &&
    a.left === b.left
  );
}

function stateEquals(a: ViewportState, b: ViewportState): boolean {
  return (
    a.layoutWidth === b.layoutWidth &&
    a.layoutHeight === b.layoutHeight &&
    a.visibleWidth === b.visibleWidth &&
    a.visibleHeight === b.visibleHeight &&
    a.visibleBottom === b.visibleBottom &&
    a.top === b.top &&
    a.bottom === b.bottom &&
    a.left === b.left &&
    a.right === b.right &&
    a.scale === b.scale &&
    a.zoomed === b.zoomed &&
    a.valid === b.valid &&
    a.keyboardOpen === b.keyboardOpen &&
    safeAreaEquals(a.safeArea, b.safeArea) &&
    safeAreaEquals(a.effectiveSafeArea, b.effectiveSafeArea)
  );
}

function ensureSafeAreaProbe(): HTMLDivElement | null {
  if (typeof document === "undefined" || !document.body) return null;
  if (safeAreaProbe && document.body.contains(safeAreaProbe)) {
    return safeAreaProbe;
  }
  const probe = document.createElement("div");
  probe.setAttribute("aria-hidden", "true");
  probe.setAttribute("data-viewport-safe-area-probe", "true");
  probe.style.position = "fixed";
  probe.style.top = "0";
  probe.style.left = "0";
  probe.style.width = "0";
  probe.style.height = "0";
  probe.style.visibility = "hidden";
  probe.style.pointerEvents = "none";
  probe.style.padding =
    "var(--safe-area-top, env(safe-area-inset-top, 0px)) var(--safe-area-right, env(safe-area-inset-right, 0px)) var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) var(--safe-area-left, env(safe-area-inset-left, 0px))";
  document.body.appendChild(probe);
  safeAreaProbe = probe;
  return probe;
}

function removeSafeAreaProbe() {
  if (safeAreaProbe?.parentNode) {
    safeAreaProbe.parentNode.removeChild(safeAreaProbe);
  }
  safeAreaProbe = null;
}

function parsePx(value: string): number {
  const parsed = Number.parseFloat(value);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
}

function readSafeAreaInsets(): SafeAreaInsets {
  const probe = ensureSafeAreaProbe();
  if (!probe || typeof window === "undefined") {
    return { ...ZERO_SAFE_AREA };
  }
  const style = window.getComputedStyle(probe);
  return {
    top: parsePx(style.paddingTop),
    right: parsePx(style.paddingRight),
    bottom: parsePx(style.paddingBottom),
    left: parsePx(style.paddingLeft),
  };
}

export function applyViewportStateToDom(
  root: HTMLElement,
  state: ViewportState,
): void {
  const hasVerticalInset = state.top > 0 || state.bottom > 0;
  if (hasVerticalInset) {
    root.style.setProperty("--viewport-layout-height", `${state.layoutHeight}px`);
    root.style.setProperty(
      "--viewport-visible-height",
      `${state.visibleHeight}px`,
    );
    root.style.setProperty(
      "--viewport-visible-bottom",
      `${state.visibleBottom}px`,
    );
    root.style.setProperty("--app-height", `${state.visibleBottom}px`);
  } else {
    root.style.removeProperty("--viewport-layout-height");
    root.style.removeProperty("--viewport-visible-height");
    root.style.removeProperty("--viewport-visible-bottom");
    root.style.removeProperty("--app-height");
  }
  root.style.setProperty("--viewport-top", `${state.top}px`);
  root.style.setProperty("--viewport-bottom", `${state.bottom}px`);
  root.style.setProperty("--viewport-left", `${state.left}px`);
  root.style.setProperty("--viewport-right", `${state.right}px`);
  root.style.setProperty("--mobile-top", `${state.top}px`);
  root.style.setProperty("--keyboard-inset", `${state.bottom}px`);
  root.dataset.keyboardOpen = state.keyboardOpen ? "true" : "false";
  root.dataset.viewportZoomed = state.zoomed ? "true" : "false";
}

export function clearViewportStateFromDom(root: HTMLElement): void {
  for (const prop of [
    "--viewport-layout-height",
    "--viewport-visible-height",
    "--viewport-visible-bottom",
    "--viewport-top",
    "--viewport-bottom",
    "--viewport-left",
    "--viewport-right",
    "--app-height",
    "--mobile-top",
    "--keyboard-inset",
  ]) {
    root.style.removeProperty(prop);
  }
  delete root.dataset.keyboardOpen;
  delete root.dataset.viewportZoomed;
}

function notifyListeners() {
  for (const listener of listeners) {
    listener();
  }
}

function recordTimeline(eventName: string, state: ViewportState) {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  const vv = window.visualViewport;
  const active = document.activeElement;
  timeline.push({
    timestamp: Date.now(),
    event: eventName,
    innerWidth: window.innerWidth,
    innerHeight: window.innerHeight,
    clientWidth: document.documentElement.clientWidth,
    clientHeight: document.documentElement.clientHeight,
    visualViewport: vv
      ? {
          width: vv.width,
          height: vv.height,
          offsetTop: vv.offsetTop,
          offsetLeft: vv.offsetLeft,
          scale: vv.scale,
        }
      : null,
    safeArea: state.safeArea,
    effectiveSafeArea: state.effectiveSafeArea,
    keyboardOpen: state.keyboardOpen,
    zoomed: state.zoomed,
    activeTag: active ? active.tagName.toLowerCase() : null,
    windowScrollY: window.scrollY,
  });
  if (timeline.length > MAX_TIMELINE_ENTRIES) {
    timeline.splice(0, timeline.length - MAX_TIMELINE_ENTRIES);
  }
}

export function getViewportTimeline(): readonly ViewportTimelineEntry[] {
  return timeline;
}

function readLiveViewportState(): ViewportState {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return DEFAULT_STATE;
  }
  const layoutWidth =
    window.innerWidth || document.documentElement.clientWidth || 0;
  const layoutHeight =
    window.innerHeight || document.documentElement.clientHeight || 0;
  const vv = window.visualViewport;
  return computeViewportState({
    layoutWidth,
    layoutHeight,
    visualViewport: vv
      ? {
          width: vv.width,
          height: vv.height,
          offsetTop: vv.offsetTop,
          offsetLeft: vv.offsetLeft,
          scale: vv.scale,
        }
      : null,
    safeArea: readSafeAreaInsets(),
  });
}

export function getViewportState(): ViewportState {
  if (installCount === 0 && typeof window !== "undefined") {
    const live = readLiveViewportState();
    if (!stateEquals(currentState, live)) {
      currentState = live;
    }
  }
  return currentState;
}

export function subscribeViewport(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useViewportState(): ViewportState {
  return useSyncExternalStore(
    subscribeViewport,
    getViewportState,
    () => DEFAULT_STATE,
  );
}

interface ViewportDebugApi {
  getState: () => ViewportState;
  getTimeline: () => readonly ViewportTimelineEntry[];
  sync: (reason?: string) => ViewportState;
}

declare global {
  interface Window {
    __BIFROST_VIEWPORT__?: ViewportDebugApi;
  }
}

export interface InstallViewportManagerOptions {
  applyToDom?: boolean;
}

export function installViewportManager(
  options: InstallViewportManagerOptions = {},
): () => void {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return () => {};
  }
  const applyToDom = options.applyToDom ?? true;

  installCount += 1;
  if (installCount > 1 && teardownActive) {
    return () => {
      installCount = Math.max(0, installCount - 1);
      if (installCount === 0 && teardownActive) {
        teardownActive();
        teardownActive = null;
      }
    };
  }

  const root = document.documentElement;
  const visualViewport = window.visualViewport;
  let rafId: number | null = null;
  let trailingEvent: string | null = null;
  const settleTimers = new Set<number>();

  const clearSettleTimers = () => {
    for (const timer of settleTimers) {
      window.clearTimeout(timer);
    }
    settleTimers.clear();
  };

  const applyNow = (eventName: string): ViewportState => {
    const next = readLiveViewportState();
    const changed = !stateEquals(currentState, next);
    currentState = next;
    if (applyToDom) {
      applyViewportStateToDom(root, next);
    }
    recordTimeline(eventName, next);
    if (changed) {
      notifyListeners();
    }
    return next;
  };

  const scheduleSettleSync = (sourceEvent: string) => {
    clearSettleTimers();
    for (const delay of SETTLE_DELAYS_MS) {
      const timer = window.setTimeout(() => {
        settleTimers.delete(timer);
        applyNow(`${sourceEvent}:settle`);
      }, delay);
      settleTimers.add(timer);
    }
  };

  const scheduleCoalescedSync = (eventName: string, withSettle = false) => {
    if (rafId === null) {
      const next = applyNow(eventName);
      if (!next.valid || withSettle) {
        scheduleSettleSync(eventName);
      }
      rafId = window.requestAnimationFrame(() => {
        rafId = null;
        const pending = trailingEvent;
        trailingEvent = null;
        if (pending) {
          const updated = applyNow(pending);
          if (!updated.valid) {
            scheduleSettleSync(pending);
          }
        }
      });
    } else {
      trailingEvent = eventName;
      if (withSettle) {
        scheduleSettleSync(eventName);
      }
    }
  };

  const handleWindowResize = () => scheduleCoalescedSync("window:resize");
  const handleOrientationChange = () =>
    scheduleCoalescedSync("window:orientationchange", true);
  const handlePageShow = () => scheduleCoalescedSync("window:pageshow", true);
  const handleFocusIn = () => scheduleCoalescedSync("window:focusin", true);
  const handleFocusOut = () => scheduleCoalescedSync("window:focusout", true);
  const handleFocus = () => scheduleCoalescedSync("window:focus", true);
  const handleTouchEnd = () => {
    if (currentState.zoomed) {
      scheduleCoalescedSync("window:touchend", true);
    }
  };
  const handleVisibilityChange = () => {
    if (!document.hidden) {
      scheduleCoalescedSync("document:visibilitychange", true);
    }
  };
  const handleVisualResize = () =>
    scheduleCoalescedSync("visualViewport:resize");
  const handleVisualScroll = () =>
    scheduleCoalescedSync("visualViewport:scroll");

  applyNow("init");

  window.addEventListener("resize", handleWindowResize, { passive: true });
  window.addEventListener("orientationchange", handleOrientationChange, {
    passive: true,
  });
  window.addEventListener("pageshow", handlePageShow, { passive: true });
  window.addEventListener("focus", handleFocus, { passive: true });
  window.addEventListener("focusin", handleFocusIn, { passive: true });
  window.addEventListener("focusout", handleFocusOut, { passive: true });
  window.addEventListener("touchend", handleTouchEnd, { passive: true });
  document.addEventListener("visibilitychange", handleVisibilityChange);
  visualViewport?.addEventListener("resize", handleVisualResize);
  visualViewport?.addEventListener("scroll", handleVisualScroll);

  window.__BIFROST_VIEWPORT__ = {
    getState: getViewportState,
    getTimeline: getViewportTimeline,
    sync: (reason = "manual") => applyNow(reason),
  };

  teardownActive = () => {
    if (rafId !== null) {
      window.cancelAnimationFrame(rafId);
      rafId = null;
    }
    clearSettleTimers();
    window.removeEventListener("resize", handleWindowResize);
    window.removeEventListener("orientationchange", handleOrientationChange);
    window.removeEventListener("pageshow", handlePageShow);
    window.removeEventListener("focus", handleFocus);
    window.removeEventListener("focusin", handleFocusIn);
    window.removeEventListener("focusout", handleFocusOut);
    window.removeEventListener("touchend", handleTouchEnd);
    document.removeEventListener("visibilitychange", handleVisibilityChange);
    visualViewport?.removeEventListener("resize", handleVisualResize);
    visualViewport?.removeEventListener("scroll", handleVisualScroll);
    if (applyToDom) {
      clearViewportStateFromDom(root);
    }
    removeSafeAreaProbe();
    delete window.__BIFROST_VIEWPORT__;
  };

  return () => {
    installCount = Math.max(0, installCount - 1);
    if (installCount === 0 && teardownActive) {
      teardownActive();
      teardownActive = null;
    }
  };
}
