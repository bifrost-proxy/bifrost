import { useSyncExternalStore } from "react";
import { isDesktopShell } from "../../runtime";
import { isUnzoomedScale } from "./viewportManager";

export const smallScreenQuery =
  "(max-width: 767px), (max-width: 1024px) and (max-height: 500px) and (pointer: coarse)";

export const touchDeviceQuery = "(pointer: coarse), (any-pointer: coarse)";

export const compactIslandQuery = "(max-width: 1024px)";

function createMediaCapability(queryText: string) {
  function getMedia() {
    return typeof window !== "undefined" && window.matchMedia?.(queryText);
  }

  function subscribe(callback: () => void) {
    const query = getMedia();
    if (!query) return () => {};
    if (!query.addEventListener) {
      query.addListener(callback);
      return () => query.removeListener(callback);
    }
    query.addEventListener("change", callback);
    return () => query.removeEventListener("change", callback);
  }

  function snapshot() {
    const query = getMedia();
    return !!query && query.matches && !isDesktopShell();
  }

  return { subscribe, snapshot };
}

const mobileNavigationCapability = createMediaCapability(smallScreenQuery);
const touchDeviceCapability = createMediaCapability(touchDeviceQuery);
const compactIslandCapability = createMediaCapability(compactIslandQuery);

export function useMobileNavigation() {
  return useSyncExternalStore(
    mobileNavigationCapability.subscribe,
    mobileNavigationCapability.snapshot,
    () => false,
  );
}

export function useCompactWorkspace() {
  return useMobileNavigation();
}

export function useTouchDevice() {
  return useSyncExternalStore(
    touchDeviceCapability.subscribe,
    touchDeviceCapability.snapshot,
    () => false,
  );
}

export function useCompactIsland() {
  return useSyncExternalStore(
    compactIslandCapability.subscribe,
    compactIslandCapability.snapshot,
    () => false,
  );
}

export function useMobileLayout() {
  return useMobileNavigation();
}

export function viewportInsets(
  height: number,
  viewport: Pick<VisualViewport, "scale" | "offsetTop" | "height">,
) {
  if (!isUnzoomedScale(viewport.scale) || viewport.height <= 0) return;
  const top = Math.max(
    0,
    Math.min(viewport.offsetTop, height - viewport.height),
  );
  return { top, bottom: Math.max(0, height - viewport.height - top) };
}

const primary = ["/activity", "/traffic", "/rules", "/settings"];
export function mobileMenu<T extends { key: string; hidden?: boolean }>(
  menu: T[],
) {
  const visible = menu.filter((item) => !item.hidden);
  return {
    primary: primary.flatMap((key) =>
      visible.filter((item) => item.key === key),
    ),
    others: visible.filter((item) => !primary.includes(item.key)),
  };
}
