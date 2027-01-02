// Bundled separately for an opaque-origin, script-only iframe.
import React from "react";
import { createRoot } from "react-dom/client";
import type { Fields, Invoke, Receipt } from "./model";

const root = createRoot(document.getElementById("root")!);
const { port1: port, port2 } = new MessageChannel();
let next = 0;
const pending = new Map<
  number,
  { resolve: (value: Receipt) => void; reject: () => void }
>();
const run: Invoke = (action, input = {}) =>
  new Promise((resolve, reject) => {
    const id = ++next;
    const data = JSON.stringify({ id, action, input });
    if (pending.size || data.length > 32768) {
      reject();
      return;
    }
    pending.set(id, { resolve, reject });
    port.postMessage(data);
  });
const sdk = Object.freeze({ run });
interface Props {
  sdk: typeof sdk;
  data: Fields;
  actions: string[];
  locale: string;
  theme: string;
  view: string;
}
let props: Props;
let App: React.ComponentType<Props>;
function render() {
  if (App) root.render(React.createElement(App, props));
}
Object.assign(window, {
  React,
  Bifrost: Object.freeze({
    mount(component: typeof App) {
      App = component;
      render();
    },
  }),
});
port.onmessage = ({ data }) => {
  if (typeof data.frameWidth === "number") {
    document.documentElement.style.setProperty(
      "--host-width",
      data.frameWidth + "px",
    );
    return;
  }
  if (data.id) {
    const task = pending.get(data.id);
    pending.delete(data.id);
    if (data.error) task?.reject();
    else task?.resolve(data.receipt);
    return;
  }
  props = { ...data.props, sdk };
  document.documentElement.style.colorScheme = props.theme;
  if (data.code) {
    const script = document.createElement("script");
    script.textContent = data.code;
    document.body.appendChild(script);
  } else render();
};
parent.postMessage(
  document.currentScript!.getAttribute("data-handshake"),
  "*",
  [port2],
);
