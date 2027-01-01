import { useEffect, useRef } from "react";
import source from "virtual:plugin-frame";
import { accepts, bind } from "./bridge";
import { nonce, type Invoke, type Fields, type View } from "./model";

export default function Sandbox({
  locale,
  mode,
  standalone,
  view,
  code,
  data,
  run,
}: {
  locale: string;
  mode: string;
  standalone?: boolean;
  view: View;
  code: string;
  data: Fields;
  run: Invoke;
}) {
  const frame = useRef<HTMLIFrameElement>(null);
  const port = useRef<MessagePort | null>(null);

  const latest = useRef({ data, run, locale, mode });
  useEffect(() => {
    latest.current = { data, run, locale, mode };
    port.current?.postMessage({
      props: {
        data,
        actions: view.actions,
        view: view.id,
        theme: mode,
        locale,
      },
    });
  }, [data, run, locale, mode, view]);
  useEffect(() => {
    const node = frame.current!;
    const challenge = nonce();
    const resize = new ResizeObserver(() =>
      port.current?.postMessage({ frameWidth: node.clientWidth }),
    );
    resize.observe(node);
    let dispose: (() => void) | undefined;
    function ready(event: MessageEvent) {
      if (port.current || !accepts(event, node.contentWindow, challenge))
        return;
      window.removeEventListener("message", ready);
      const channel = event.ports[0];
      port.current = channel;
      dispose = bind(channel, view.actions, (action, input) =>
        latest.current.run(action, input),
      );
      const { data, locale, mode } = latest.current;
      channel.postMessage({ frameWidth: node.clientWidth });
      channel.postMessage({
        code,
        props: {
          data,
          locale,
          view: view.id,
          theme: mode,
          actions: view.actions,
        },
      });
    }
    window.addEventListener("message", ready);
    node.srcdoc = `<!doctype html><meta charset=utf-8>
 <meta name="viewport" content="width=device-width, initial-scale=1">
 <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; object-src 'none'; connect-src 'none'; frame-src 'none'; worker-src 'none'">
 <meta name="referrer" content="no-referrer"><style>
 :root{--panel:color-mix(in srgb, CanvasText 7%, Canvas)}
 body{font:15px system-ui;color:CanvasText;overflow-wrap:anywhere;margin:8px;max-width:calc(var(--host-width,100vw) - 16px)}
 button{border:none;background:var(--panel);color:inherit;padding:10px 14px;margin:4px;border-radius:8px;cursor:pointer;font:inherit}
 </style><body><div id="root"></div><script data-handshake="${challenge}">${source.replace(/<\/script/gi, "<\\/script")}</script>`;
    return () => {
      window.removeEventListener("message", ready);
      resize.disconnect();
      dispose?.();
      port.current = null;
    };
  }, [view, code]);
  return (
    <iframe
      ref={frame}
      title={view.title}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      style={{
        width: "100%",
        height: standalone ? "calc(100dvh - 135px)" : 410,
        border: 0,
      }}
    />
  );
}
