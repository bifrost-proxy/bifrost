import { renderToStaticMarkup } from "react-dom/server";
import { it, expect, vi } from "vitest";
import VpnClient from "./index";

it("never offers upload or system authorization on a remote admin page", () => {
  vi.stubGlobal("location", { hostname: "gateway.example.org" });
  try {
    const html = renderToStaticMarkup(<VpnClient />);
    expect(html).toContain('data-testid="vpn-remote"');
    expect(html).not.toContain('type="file"');
    expect(html).not.toContain('data-testid="vpn-setup"');
  } finally {
    vi.unstubAllGlobals();
  }
});

import LiveRules from "./LiveRules";
it("shows live selection, health and an unsuccessful refresh without a credential", () => {
  const html = renderToStaticMarkup(
    <LiveRules
      busy={false}
      submit={() => {}}
      data={{
        refresh: {
          loading: false,
          pending: false,
          failed: true,
          reason: "manual",
          last_success: 1200,
          applied: 7,
        },
        sets: 1,
        interval_seconds: 900,
        feeds: [
          { tag: "regional", http_client: "test", update_interval: "1h" },
        ],
        outbounds: [
          {
            index: 0,
            type: "trojan",
            tag: "entry-test",
            latency_ms: 12,
            enabled: true,
          },
          {
            index: 1,
            type: "selector",
            tag: "pool-test",
            latency_ms: null,
            enabled: true,
            selected: 0,
            members: [0],
          },
        ],
        rules: [{ index: 0, action: "Reject", enabled: true, locked: true }],
      }}
    />,
  );
  expect(html).toContain("pool-test");
  expect(html).toContain("12 ms");
  expect(html).toContain("v7");
  expect(html).toContain("900 s");
  expect(html).toContain("ant-alert-warning");
  expect(html).not.toContain("password");
});
