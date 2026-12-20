import { afterEach, describe, expect, it } from "vitest";
import {
  applyViewportStateToDom,
  clearViewportStateFromDom,
  computeViewportState,
  installViewportManager,
  isUnzoomedScale,
} from "./viewportManager";

describe("viewportManager", () => {
  afterEach(() => {
    clearViewportStateFromDom(document.documentElement);
  });

  it("accepts floating-point scale values near 1 and rejects real pinch zoom", () => {
    expect(isUnzoomedScale(1)).toBe(true);
    expect(isUnzoomedScale(0.9994)).toBe(true);
    expect(isUnzoomedScale(1.015)).toBe(true);
    expect(isUnzoomedScale(1.05)).toBe(false);
    expect(isUnzoomedScale(2)).toBe(false);
    expect(isUnzoomedScale(Number.NaN)).toBe(false);
  });

  it("computes unified visible bottom, keyboard detection, and effective bottom safe area", () => {
    const closed = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 844, offsetTop: 0, offsetLeft: 0, scale: 1 },
      safeArea: { top: 47, right: 0, bottom: 34, left: 0 },
    });
    expect(closed.visibleBottom).toBe(844);
    expect(closed.keyboardOpen).toBe(false);
    expect(closed.effectiveSafeArea.bottom).toBe(34);
    expect(closed.effectiveSafeArea.top).toBe(47);

    const toolbarShrink = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 794, offsetTop: 0, offsetLeft: 0, scale: 1 },
      safeArea: { top: 47, right: 0, bottom: 34, left: 0 },
    });
    expect(toolbarShrink.bottom).toBe(50);
    expect(toolbarShrink.keyboardOpen).toBe(false);
    expect(toolbarShrink.effectiveSafeArea.bottom).toBe(34);

    const keyboardOpen = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 461, offsetTop: 105, offsetLeft: 0, scale: 1.004 },
      safeArea: { top: 47, right: 0, bottom: 34, left: 0 },
    });
    expect(keyboardOpen.top).toBe(105);
    expect(keyboardOpen.bottom).toBe(278);
    expect(keyboardOpen.visibleBottom).toBe(566);
    expect(keyboardOpen.keyboardOpen).toBe(true);
    expect(keyboardOpen.effectiveSafeArea.bottom).toBe(0);
    expect(keyboardOpen.effectiveSafeArea.top).toBe(47);
  });

  it("clears stale keyboard offsets when pinch-zoomed or visualViewport height is invalid", () => {
    const zoomed = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 220, height: 320, offsetTop: 110, offsetLeft: 40, scale: 1.75 },
      safeArea: { top: 47, bottom: 34 },
    });
    expect(zoomed.zoomed).toBe(true);
    expect(zoomed.keyboardOpen).toBe(false);
    expect(zoomed.top).toBe(0);
    expect(zoomed.bottom).toBe(0);
    expect(zoomed.visibleBottom).toBe(844);
    expect(zoomed.effectiveSafeArea.bottom).toBe(34);

    const invalid = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 0, offsetTop: 60, offsetLeft: 0, scale: 1 },
      safeArea: { top: 47, bottom: 34 },
    });
    expect(invalid.valid).toBe(false);
    expect(invalid.keyboardOpen).toBe(false);
    expect(invalid.top).toBe(0);
    expect(invalid.bottom).toBe(0);
    expect(invalid.visibleBottom).toBe(844);
  });

  it("applies and clears DOM custom properties and keyboard dataset flags", () => {
    const root = document.documentElement;
    const keyboardState = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 470, offsetTop: 70, offsetLeft: 0, scale: 1 },
      safeArea: { bottom: 34 },
    });
    applyViewportStateToDom(root, keyboardState);
    expect(root.style.getPropertyValue("--viewport-top")).toBe("70px");
    expect(root.style.getPropertyValue("--viewport-bottom")).toBe("304px");
    expect(root.style.getPropertyValue("--viewport-visible-bottom")).toBe("540px");
    expect(root.style.getPropertyValue("--keyboard-inset")).toBe("304px");
    expect(root.dataset.keyboardOpen).toBe("true");
    expect(root.dataset.viewportZoomed).toBe("false");

    const zoomedState = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 200, height: 420, offsetTop: 70, offsetLeft: 0, scale: 1.8 },
      safeArea: { bottom: 34 },
    });
    applyViewportStateToDom(root, zoomedState);
    expect(root.style.getPropertyValue("--viewport-bottom")).toBe("0px");
    expect(root.style.getPropertyValue("--keyboard-inset")).toBe("0px");
    expect(root.style.getPropertyValue("--viewport-visible-bottom")).toBe("");
    expect(root.style.getPropertyValue("--app-height")).toBe("");
    expect(root.dataset.keyboardOpen).toBe("false");
    expect(root.dataset.viewportZoomed).toBe("true");

    clearViewportStateFromDom(root);
    expect(root.style.getPropertyValue("--viewport-visible-bottom")).toBe("");
    expect(root.dataset.keyboardOpen).toBeUndefined();
  });

  it("respects applyToDom=false for native desktop shell without touching root CSS variables", () => {
    const uninstall = installViewportManager({ applyToDom: false });
    try {
      expect(document.documentElement.style.getPropertyValue("--app-height")).toBe("");
      expect(document.documentElement.dataset.keyboardOpen).toBeUndefined();
      expect(window.__BIFROST_VIEWPORT__?.getTimeline().length).toBeGreaterThan(0);
    } finally {
      uninstall();
    }
  });
});
