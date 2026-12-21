import { describe, expect, it } from "vitest";
import { computeViewportState } from "../../components/Layout/viewportManager";
import { computeIslandBounds, resolveIslandGeometry } from "./islandLayout";

describe("islandLayout", () => {
  it("clamps trigger and computes expand direction from actual rendered position when keyboard opens", () => {
    const viewport = computeViewportState({
      layoutWidth: 390,
      layoutHeight: 844,
      visualViewport: { width: 390, height: 420, offsetTop: 60, offsetLeft: 0, scale: 1 },
      safeArea: { top: 47, right: 0, bottom: 34, left: 0 },
    });
    const bounds = computeIslandBounds({
      viewport,
      bottomBarHeight: 60,
      topOffset: 6,
    });

    // Visible span is [60 + 47 + 6 = 113, 480 - 60 - 6 = 414]
    expect(bounds.top).toBe(113);
    expect(bounds.bottom).toBe(414);

    // Dragged near bottom before keyboard opened (y = 665)
    const geometry = resolveIslandGeometry({
      bounds,
      triggerWidth: 36,
      triggerHeight: 30,
      position: { x: 100, y: 665 },
      compact: true,
      avoidReplayBar: false,
    });

    expect(geometry.y).toBe(384);
    expect(geometry.openUp).toBe(true);
    expect(geometry.panelTop).toBe(380);
    expect(geometry.panelTop - geometry.panelMaxHeight).toBeGreaterThanOrEqual(
      bounds.top,
    );
  });

  it("never overlaps trigger on short landscape viewports and offsets away from Replay mode bar", () => {
    const viewport = computeViewportState({
      layoutWidth: 844,
      layoutHeight: 390,
      visualViewport: { width: 844, height: 390, offsetTop: 0, offsetLeft: 0, scale: 1 },
      safeArea: { top: 0, right: 44, bottom: 21, left: 44 },
    });
    const bounds = computeIslandBounds({
      viewport,
      bottomBarHeight: 73,
      topOffset: 6,
    });

    const replayDefault = resolveIslandGeometry({
      bounds,
      triggerWidth: 36,
      triggerHeight: 30,
      position: null,
      compact: true,
      avoidReplayBar: true,
    });

    expect(replayDefault.x).toBe(bounds.right - 36 - 48);
    expect(replayDefault.openUp).toBe(false);
    expect(replayDefault.panelTop).toBe(replayDefault.y + 30 + 4);
    expect(replayDefault.panelTop + replayDefault.panelMaxHeight).toBeLessThanOrEqual(
      bounds.bottom,
    );

    const midLandscape = resolveIslandGeometry({
      bounds,
      triggerWidth: 36,
      triggerHeight: 30,
      position: { x: 200, y: 150 },
      compact: true,
      avoidReplayBar: false,
    });
    if (midLandscape.openUp) {
      expect(midLandscape.panelTop).toBeLessThan(midLandscape.y);
    } else {
      expect(midLandscape.panelTop).toBeGreaterThanOrEqual(midLandscape.y + 30);
    }
  });
});
