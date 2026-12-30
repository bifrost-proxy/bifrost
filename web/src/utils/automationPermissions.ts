import type {
  AutomationStatusReport,
  CuaHelperStatus,
  PermissionState,
  PermissionTarget,
} from "../api/remoteInvoke";

export const PERMISSION_REFRESH_POLL_INTERVAL_MS = 1500;
export const PERMISSION_REFRESH_POLL_MAX_ATTEMPTS = 6;

export type HelperPermissionId =
  | "accessibility"
  | "screen_recording"
  | "automation";

export interface HelperPermissionEntry {
  id: HelperPermissionId;
  label: string;
  state: PermissionState;
}

export function getHelperPermissionItems(
  helper: CuaHelperStatus | null,
): HelperPermissionEntry[] {
  const running = Boolean(helper?.running);
  return [
    {
      id: "accessibility",
      label: "Accessibility",
      state: running
        ? helper?.accessibility_trusted
          ? "granted"
          : "denied"
        : "unknown",
    },
    {
      id: "screen_recording",
      label: "Screen Recording",
      state: running
        ? helper?.screen_recording_granted
          ? "granted"
          : "denied"
        : "unknown",
    },
    {
      id: "automation",
      label: "Automation",
      state: running ? (helper?.automation_permission ?? "unknown") : "unknown",
    },
  ];
}

export function isPermissionGranted(
  report: AutomationStatusReport | null,
  helper: CuaHelperStatus | null,
  permissionId: string,
  target: PermissionTarget = "local",
): boolean {
  if (target === "helper") {
    const resolved = helper ?? report?.cua_helper ?? null;
    if (!resolved?.running) {
      return false;
    }
    switch (permissionId) {
      case "accessibility":
        return resolved.accessibility_trusted;
      case "screen_recording":
        return resolved.screen_recording_granted;
      case "automation":
        return resolved.automation_permission === "granted";
      default:
        return false;
    }
  }
  return (
    report?.permissions.items.find((item) => item.id === permissionId)
      ?.state === "granted"
  );
}

export function formatPermissionOpenFeedback(
  permissionId: string,
  target: PermissionTarget,
  grantedNow: boolean,
): { kind: "success" | "info"; text: string } {
  const label =
    permissionId === "accessibility"
      ? "Accessibility"
      : permissionId === "screen_recording"
        ? "Screen Recording"
        : permissionId === "automation"
          ? "Automation"
          : permissionId;

  if (grantedNow) {
    return {
      kind: "success",
      text:
        target === "helper"
          ? `Bifrost Computer Use.app ${label} permission is granted.`
          : `${label} permission is granted.`,
    };
  }

  if (target === "helper") {
    return {
      kind: "info",
      text: `Requested ${label} permission for Bifrost Computer Use.app. Check the macOS prompt. Status will refresh automatically.`,
    };
  }

  if (permissionId === "automation") {
    return {
      kind: "info",
      text: "Requested macOS Automation consent and opened System Settings. Status will refresh automatically.",
    };
  }

  return {
    kind: "info",
    text: "Opened macOS System Settings. Status will refresh automatically once granted.",
  };
}

export function isCuaHelperUpgradeRequired(
  helper: CuaHelperStatus | null | undefined,
): boolean {
  if (!helper) {
    return false;
  }
  if (helper.upgrade_required) {
    return true;
  }
  if (
    typeof helper.required_protocol_version === "number" &&
    typeof helper.protocol_version === "number"
  ) {
    return helper.protocol_version < helper.required_protocol_version;
  }
  return false;
}

export function formatCuaHelperUpgradeNotice(helper: CuaHelperStatus): string {
  const required = helper.required_protocol_version;
  const actual = helper.protocol_version;
  if (typeof actual === "number" && typeof required === "number") {
    return `Bifrost Computer Use.app is outdated (protocol v${actual}, requires v${required}). Update and relaunch the helper to restore full compatibility.`;
  }
  if (typeof required === "number") {
    return `Bifrost Computer Use.app is outdated (requires protocol v${required}). Update and relaunch the helper to restore full compatibility.`;
  }
  return "Bifrost Computer Use.app is outdated. Update and relaunch the helper to restore full compatibility.";
}
