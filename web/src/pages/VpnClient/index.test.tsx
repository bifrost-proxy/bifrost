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
