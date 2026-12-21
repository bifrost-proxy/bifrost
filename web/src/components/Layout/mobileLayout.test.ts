import { describe, expect, it } from "vitest";
import {
  compactIslandQuery,
  mobileMenu,
  smallScreenQuery,
  touchDeviceQuery,
  viewportInsets,
} from "./mobileLayout";

describe("mobile layout", () => {
  it("preserves the order and visibility of secondary routes", () => {
    const routes = [
      "/activity",
      "/traffic",
      "/replay",
      "/rules",
      "/values",
      "/scripts",
      "/ai",
      "/devtools",
      "/groups",
      "/notifications",
      "/settings",
    ];
    const entries = routes.map((key) => ({ key, hidden: key === "/groups" }));
    const { primary, others } = mobileMenu(entries);
    expect(primary.map((e) => e.key)).toEqual([
      "/activity",
      "/traffic",
      "/rules",
      "/settings",
    ]);
    expect(others.map((e) => e.key)).toEqual([
      "/replay",
      "/values",
      "/scripts",
      "/ai",
      "/devtools",
      "/notifications",
    ]);
    expect(
      mobileMenu(routes.map((key) => ({ key }))).others.some(
        (i) => i.key === "/groups",
      ),
    ).toBe(true);
    expect(mobileMenu([])).toEqual({ primary: [], others: [] });
  });
  it("reserves only occluded pixels and ignores pinch zoom or incomplete geometry", () => {
    const vp = { height: 844, offsetTop: 0, scale: 1 };
    expect(viewportInsets(844, vp)).toEqual({ top: 0, bottom: 0 });
    expect(viewportInsets(844, { ...vp, height: 470, offsetTop: 70 })).toEqual({
      top: 70,
      bottom: 304,
    });
    expect(viewportInsets(844, { ...vp, height: 470, offsetTop: -15 })).toEqual(
      { top: 0, bottom: 374 },
    );
    expect(viewportInsets(844, { ...vp, offsetTop: 100 })).toEqual({
      top: 0,
      bottom: 0,
    });
    expect(viewportInsets(844, { ...vp, height: 500, offsetTop: 40, scale: 1.005 })).toEqual({
      top: 40,
      bottom: 304,
    });
    expect(viewportInsets(844, { ...vp, scale: 2 })).toBeUndefined();
    expect(viewportInsets(844, { ...vp, height: 0 })).toBeUndefined();
  });
  it("decouples navigation, touch input, and compact island queries including large phone landscape", () => {
    expect(smallScreenQuery).toContain("max-width: 767px");
    expect(smallScreenQuery).toContain("max-width: 1024px");
    expect(smallScreenQuery).toContain("max-height: 500px");
    expect(touchDeviceQuery).toContain("pointer: coarse");
    expect(compactIslandQuery).toBe("(max-width: 1024px)");
  });
});
