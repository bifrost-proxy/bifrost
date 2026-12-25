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
      state: running
        ? (helper?.automation_permission ?? "unknown")
        : "unknown",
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
      text: `Requested ${label} permission for Bifrost Computer Use.app and opened System Settings. Status will refresh automatically.`,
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
