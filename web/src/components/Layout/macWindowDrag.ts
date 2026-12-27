import type { MouseEvent } from "react";
import { getCurrentDesktopWindow } from "../../desktop/tauri";

// A root-wide Tauri "deep" region would also capture editors, custom
// splitters and selectable text. Only accept direct hits on layout surfaces.
const excluded = [
  "[data-tauri-drag-region]",
  "a,button,input,textarea,select,label,summary,dialog",
  "table,pre,code,iframe,canvas,video,audio",
  "[contenteditable],[tabindex]:not([role=tabpanel]),[draggable=true]",
  '[role]:not([role="presentation"],[role="none"],[role="main"],[role="region"],[role="tabpanel"])',
  ".monaco-editor,.rules-island,.availability-check-notification-center",
  ".ant-modal-root,.ant-drawer,.ant-popover,.ant-dropdown,.ant-select,.ant-slider",
].join(",");

export function handleMacWindowMouseDown(event: MouseEvent<HTMLDivElement>) {
  const { target, currentTarget } = event;
  if (
    event.defaultPrevented ||
    event.button !== 0 ||
    event.detail !== 1 ||
    event.ctrlKey ||
    event.metaKey ||
    event.altKey ||
    event.shiftKey ||
    !(target instanceof HTMLElement) ||
    !currentTarget.contains(target) || // React portals bubble outside their DOM tree.
    target.closest(excluded) ||
    !target.matches(
      "div,main,section,article,aside,nav,header,footer,ul,ol,h1,h2",
    )
  ) {
    return;
  }

  const { cursor } = getComputedStyle(target);
  if (cursor && cursor !== "auto" && cursor !== "default") return;

  // A heading is a drag handle. Leave other text to WebKit for selection.
  if (
    !target.matches("h1,h2") &&
    Array.from(target.childNodes).some(
      (node) => node.nodeType === Node.TEXT_NODE && node.textContent?.trim(),
    )
  ) {
    return;
  }

  const desktopWindow = getCurrentDesktopWindow();
  if (!desktopWindow) return;
  event.preventDefault();
  void desktopWindow.startDragging().catch((error: unknown) => {
    console.warn("[desktop-window] failed to drag window", error);
  });
}
