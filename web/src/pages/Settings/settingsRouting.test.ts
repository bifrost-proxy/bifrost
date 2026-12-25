import { describe, expect, it } from "vitest";
import { resolveSettingsRoute, SETTINGS_TABS } from "./settingsRouting";

function params(query = "") {
  return new URLSearchParams(query);
}

describe("Settings route resolution", () => {
  it("exposes exactly the 5 slim settings tabs", () => {
    expect(SETTINGS_TABS).toEqual([
      "proxy",
      "certificate",
      "performance",
      "security",
      "general",
    ]);
  });

  it("redirects promoted standalone tabs while preserving extra query params", () => {
    expect(resolveSettingsRoute(params("tab=metrics"))).toEqual({
      kind: "redirect",
      to: "/observe",
    });
    expect(resolveSettingsRoute(params("tab=metrics&view=health"))).toEqual({
      kind: "redirect",
      to: "/observe?view=health",
    });
    expect(resolveSettingsRoute(params("tab=metrics&view=breakdown"))).toEqual({
      kind: "redirect",
      to: "/observe?view=breakdown",
    });
    expect(resolveSettingsRoute(params("tab=policy"))).toEqual({
      kind: "redirect",
      to: "/policy",
    });
    expect(resolveSettingsRoute(params("tab=policy&section=devices"))).toEqual({
      kind: "redirect",
      to: "/policy?section=devices",
    });
    expect(resolveSettingsRoute(params("tab=remote-invoke"))).toEqual({
      kind: "redirect",
      to: "/remote-invoke",
    });
  });

  it("maps legacy security and general tabs to their merged destinations", () => {
    expect(resolveSettingsRoute(params("tab=access"))).toEqual({
      kind: "tab",
      tab: "security",
      legacySection: "access",
    });
    expect(resolveSettingsRoute(params("tab=remote"))).toEqual({
      kind: "tab",
      tab: "security",
      legacySection: "remote",
    });
    expect(resolveSettingsRoute(params("tab=sync"))).toEqual({
      kind: "tab",
      tab: "general",
      legacySection: "sync",
    });
    expect(resolveSettingsRoute(params("tab=tray"))).toEqual({
      kind: "tab",
      tab: "general",
      legacySection: "tray",
    });
    expect(resolveSettingsRoute(params("tab=language"))).toEqual({
      kind: "tab",
      tab: "general",
      legacySection: "language",
    });
  });

  it("maps tls/cert aliases and falls back unknown or missing tabs to proxy", () => {
    expect(resolveSettingsRoute(params("tab=tls"))).toEqual({
      kind: "tab",
      tab: "proxy",
      legacySection: null,
    });
    expect(resolveSettingsRoute(params("tab=cert"))).toEqual({
      kind: "tab",
      tab: "certificate",
      legacySection: null,
    });
    expect(resolveSettingsRoute(params())).toEqual({
      kind: "tab",
      tab: "proxy",
      legacySection: null,
    });
    expect(resolveSettingsRoute(params("tab=nonexistent"))).toEqual({
      kind: "tab",
      tab: "proxy",
      legacySection: null,
    });
  });
});
