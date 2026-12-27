import type { MouseEvent as ReactMouseEvent } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { handleMacWindowMouseDown } from "./macWindowDrag";

const startDragging = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../../desktop/tauri", () => ({
  getCurrentDesktopWindow: () => ({ startDragging }),
}));

function press(markup: string, options: MouseEventInit = {}) {
  const root = document.createElement("div");
  root.innerHTML = markup;
  document.body.append(root);
  const target = root.querySelector("[data-hit]")!;
  const event = new MouseEvent("mousedown", {
    bubbles: true,
    cancelable: true,
    detail: 1,
    ...options,
  });
  root.onmousedown = (e) =>
    handleMacWindowMouseDown(e as unknown as ReactMouseEvent<HTMLDivElement>);
  target.dispatchEvent(event);
  return event.defaultPrevented;
}

afterEach(() => {
  document.body.replaceChildren();
  startDragging.mockClear();
});

describe("macOS window mouse down", () => {
  it.each([
    "<div data-hit><button>Settings</button></div>",
    '<main><section data-hit><a href="#">Tool</a></section></main>',
    "<h1 data-hit>Toolbox</h1>",
    "<h2 data-hit>Proxy</h2>",
    "<header data-hit></header>",
    '<div role="tabpanel" tabindex="0"><div data-hit></div></div>',
  ])("starts one native drag for %s", (html) => {
    expect(press(html)).toBe(true);
    expect(startDragging).toHaveBeenCalledTimes(1);
  });

  it.each([
    "<div data-tauri-drag-region data-hit></div>",
    '<div data-tauri-drag-region="false"><div data-hit></div></div>',
    "<button><div data-hit></div></button>",
    '<a href="#"><h2 data-hit>Replay</h2></a>',
    '<div role="button"><div data-hit></div></div>',
    '<div style="cursor:pointer" data-hit> </div>',
    '<div style="cursor:col-resize" data-hit></div>',
    "<div data-hit>selectable text</div>",
    "<input data-hit>",
    "<div contenteditable><div data-hit></div></div>",
    '<div class="monaco-editor"><div data-hit></div></div>',
    '<div class="rules-island"><div data-hit></div></div>',
    '<div class="ant-modal-root"><div data-hit></div></div>',
    '<div draggable="true" data-hit></div>',
  ])("preserves the original handler for %s", (html) => {
    expect(press(html)).toBe(false);
    expect(startDragging).not.toHaveBeenCalled();
  });

  it.each([
    { button: 2 },
    { detail: 2 },
    { ctrlKey: true },
    { shiftKey: true },
  ])("ignores alternate clicks %j", (options) => {
    expect(press("<div data-hit></div>", options)).toBe(false);
    expect(startDragging).not.toHaveBeenCalled();
  });
});
