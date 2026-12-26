// HTTP/1 browsers have a small connection pool per origin. Two indefinite
// streams per tab can otherwise prevent even a navigation or CSRF request.
export function sharePendingStreams(
  start: (notify: () => void) => () => void,
  refresh: () => void,
) {
  const lock = navigator.locks;
  if (!lock || typeof BroadcastChannel === "undefined") {
    // Insecure origins may not support Web Locks. Bound connections there too.
    const timer = window.setInterval(refresh, 10000);
    return () => window.clearInterval(timer);
  }
  const id = "bifrost-pending-v1";
  const channel = new BroadcastChannel(id);
  // Only invalidate. Each tab fetches through its own authenticated client.
  channel.onmessage = refresh;
  const controller = new AbortController();
  const { signal } = controller;
  let stop: (() => void) | undefined;
  let release: (() => void) | undefined;
  let timer: number | undefined;
  void lock
    .request(id, { signal }, async () => {
      if (signal.aborted) return;
      stop = start(() => {
        if (!signal.aborted) channel.postMessage("refresh");
      });
      refresh();
      await new Promise<void>((resolve) => {
        release = resolve;
      });
    })
    .catch(() => {
      if (!signal.aborted) timer = window.setInterval(refresh, 10000);
    });
  return () => {
    if (signal.aborted) return;
    controller.abort();
    stop?.();
    window.clearInterval(timer);
    channel.close();
    release?.();
  };
}
