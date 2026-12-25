export const SETTINGS_TABS = [
  "proxy",
  "certificate",
  "performance",
  "security",
  "general",
] as const;

export type SettingsTabKey = (typeof SETTINGS_TABS)[number];

export type LegacySettingsSection =
  | "access"
  | "remote"
  | "sync"
  | "tray"
  | "language"
  | null;

export type SettingsRouteResolution =
  | { kind: "redirect"; to: string }
  | {
      kind: "tab";
      tab: SettingsTabKey;
      legacySection: LegacySettingsSection;
    };

const REDIRECT_TARGETS: Record<string, string> = {
  metrics: "/observe",
  policy: "/policy",
  "remote-invoke": "/remote-invoke",
};

function buildRedirectTarget(pathname: string, params: URLSearchParams): string {
  const next = new URLSearchParams(params);
  next.delete("tab");
  const query = next.toString();
  return query ? `${pathname}?${query}` : pathname;
}

export function resolveSettingsRoute(
  searchParams: URLSearchParams,
): SettingsRouteResolution {
  const rawTab = searchParams.get("tab")?.trim() ?? "";

  if (rawTab && rawTab in REDIRECT_TARGETS) {
    return {
      kind: "redirect",
      to: buildRedirectTarget(REDIRECT_TARGETS[rawTab], searchParams),
    };
  }

  switch (rawTab) {
    case "proxy":
    case "tls":
      return { kind: "tab", tab: "proxy", legacySection: null };
    case "certificate":
    case "cert":
      return { kind: "tab", tab: "certificate", legacySection: null };
    case "performance":
      return { kind: "tab", tab: "performance", legacySection: null };
    case "security":
      return { kind: "tab", tab: "security", legacySection: null };
    case "access":
      return { kind: "tab", tab: "security", legacySection: "access" };
    case "remote":
      return { kind: "tab", tab: "security", legacySection: "remote" };
    case "general":
      return { kind: "tab", tab: "general", legacySection: null };
    case "sync":
      return { kind: "tab", tab: "general", legacySection: "sync" };
    case "tray":
      return { kind: "tab", tab: "general", legacySection: "tray" };
    case "language":
      return { kind: "tab", tab: "general", legacySection: "language" };
    default:
      return { kind: "tab", tab: "proxy", legacySection: null };
  }
}
