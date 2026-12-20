import { useSyncExternalStore } from "react";
import { isDesktopShell } from "../../runtime";

export const smallScreenQuery =
  "(max-width: 767px), (max-width: 959px) and (max-height: 500px) and (pointer: coarse)";

function media() {
  return typeof window !== "undefined" && window.matchMedia?.(smallScreenQuery);
}

function subscribe(callback: () => void) {
  const query = media();
  if (!query) return () => {};
  if (!query.addEventListener) {
    query.addListener(callback);
    return () => query.removeListener(callback);
  }
  query.addEventListener("change", callback);
  return () => query.removeEventListener("change", callback);
}
function isSmall() {
  const query = media();
  return !!query && query.matches && !isDesktopShell();
}
export function useMobileLayout() {
  return useSyncExternalStore(subscribe, isSmall, () => false);
}

export function viewportInsets(
  height: number,
  viewport: Pick<VisualViewport, "scale" | "offsetTop" | "height">,
) {
  if (viewport.scale !== 1 || viewport.height <= 0) return;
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
