import { describe, expect, it } from "vitest";
import type {
  AutomationStatusReport,
  CuaHelperStatus,
} from "../api/remoteInvoke";
import {
  formatCuaHelperUpgradeNotice,
  formatPermissionOpenFeedback,
  getHelperPermissionItems,
  isCuaHelperUpgradeRequired,
  isPermissionGranted,
} from "./automationPermissions";

function makeHelper(overrides: Partial<CuaHelperStatus> = {}): CuaHelperStatus {
  return {
    installed: true,
    app_path: "~/.bifrost/helpers/Bifrost Computer Use.app",
    bundle_id: "com.bifrost.computer-use",
    signed: true,
    running: true,
    pid: 4242,
    accessibility_trusted: true,
    screen_recording_granted: false,
    automation_permission: "unknown",
    overlay_available: true,
    ...overrides,
  };
}

function makeReport(
  automationState: "granted" | "denied" | "unknown" = "unknown",
  helper?: CuaHelperStatus,
): AutomationStatusReport {
  return {
    permissions: {
      platform: "macos",
      carrier: {
        kind: "desktop_app",
        display_name: "Bifrost.app",
        executable_path: "/Applications/Bifrost.app/Contents/MacOS/bifrost",
      },
      computer_use_supported: true,
      computer_use_ready: true,
      items: [
        {
          id: "accessibility",
          title: "Accessibility (辅助功能)",
          state: "granted",
          required_for: "AX tree",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
          guidance: "Enable Accessibility",
        },
        {
          id: "screen_recording",
          title: "Screen Recording (屏幕录制)",
          state: "granted",
          required_for: "Screenshots",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
          guidance: "Enable Screen Recording",
        },
        {
          id: "automation",
          title: "Automation (自动化)",
          state: automationState,
          required_for: "Activate apps",
          settings_url:
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
          guidance: "Approve Automation",
        },
      ],
    },
    browser: {
      enabled: true,
      endpoint: "http://127.0.0.1:9222",
      connected: true,
      open_tabs: 1,
      installed_browsers: [],
      managed_profile_dir: "~/.bifrost/browser-profile",
    },
    config: {
      computer_use: {
        enabled: true,
        allowed_apps: [],
        blocked_apps: [],
        max_screenshot_width: 1920,
      },
      browser_use: {
        enabled: true,
        managed_cdp_port: 9222,
        preferred_browser: "auto",
        use_bifrost_proxy: false,
        allowed_origins: [],
        headless: false,
      },
      onboarding: { dismissed: false },
    },
    abort: { aborted: false },
    cua_helper: helper,
    should_prompt_onboarding: true,
  };
}

describe("automationPermissions helpers", () => {
  it("maps helper TCC items for stopped and running helper states", () => {
    expect(getHelperPermissionItems(null)).toEqual([
      { id: "accessibility", label: "Accessibility", state: "unknown" },
      { id: "screen_recording", label: "Screen Recording", state: "unknown" },
      { id: "automation", label: "Automation", state: "unknown" },
    ]);

    expect(
      getHelperPermissionItems(
        makeHelper({
          running: false,
          accessibility_trusted: true,
          screen_recording_granted: true,
          automation_permission: "granted",
        }),
      ),
    ).toEqual([
      { id: "accessibility", label: "Accessibility", state: "unknown" },
      { id: "screen_recording", label: "Screen Recording", state: "unknown" },
      { id: "automation", label: "Automation", state: "unknown" },
    ]);

    expect(
      getHelperPermissionItems(
        makeHelper({
          running: true,
          accessibility_trusted: true,
          screen_recording_granted: false,
          automation_permission: "denied",
        }),
      ),
    ).toEqual([
      { id: "accessibility", label: "Accessibility", state: "granted" },
      { id: "screen_recording", label: "Screen Recording", state: "denied" },
      { id: "automation", label: "Automation", state: "denied" },
    ]);
  });

  it("evaluates local and helper permission grant status accurately", () => {
    const reportUnknown = makeReport("unknown");
    const reportGranted = makeReport("granted");
    const helper = makeHelper({
      accessibility_trusted: true,
      screen_recording_granted: false,
      automation_permission: "granted",
    });

    expect(isPermissionGranted(reportUnknown, helper, "automation", "local")).toBe(false);
    expect(isPermissionGranted(reportGranted, helper, "automation", "local")).toBe(true);
    expect(isPermissionGranted(reportUnknown, helper, "accessibility", "helper")).toBe(true);
    expect(isPermissionGranted(reportUnknown, helper, "screen_recording", "helper")).toBe(false);
    expect(isPermissionGranted(reportUnknown, helper, "automation", "helper")).toBe(true);
    expect(isPermissionGranted(reportUnknown, helper, "other", "helper")).toBe(false);
    expect(
      isPermissionGranted(
        reportUnknown,
        makeHelper({ running: false, automation_permission: "granted" }),
        "automation",
        "helper",
      ),
    ).toBe(false);
  });

  it("formats clear feedback messages for immediate grant and deferred consent", () => {
    expect(formatPermissionOpenFeedback("automation", "local", true)).toEqual({
      kind: "success",
      text: "Automation permission is granted.",
    });
    expect(formatPermissionOpenFeedback("automation", "helper", true)).toEqual({
      kind: "success",
      text: "Bifrost Computer Use.app Automation permission is granted.",
    });
    expect(formatPermissionOpenFeedback("automation", "local", false).kind).toBe("info");
    expect(formatPermissionOpenFeedback("automation", "local", false).text).toContain(
      "Automation consent",
    );
    expect(formatPermissionOpenFeedback("accessibility", "helper", false).text).toContain(
      "Bifrost Computer Use.app",
    );
    expect(formatPermissionOpenFeedback("screen_recording", "local", false).text).toContain(
      "refresh automatically",
    );
  });

  it("detects when the CUA helper requires an upgrade and formats the notice", () => {
    expect(isCuaHelperUpgradeRequired(null)).toBe(false);
    expect(isCuaHelperUpgradeRequired(undefined)).toBe(false);
    expect(
      isCuaHelperUpgradeRequired(
        makeHelper({
          protocol_version: 3,
          required_protocol_version: 3,
          upgrade_required: false,
        }),
      ),
    ).toBe(false);
    expect(
      isCuaHelperUpgradeRequired(
        makeHelper({
          protocol_version: 2,
          required_protocol_version: 3,
          upgrade_required: true,
        }),
      ),
    ).toBe(true);
    expect(
      isCuaHelperUpgradeRequired(
        makeHelper({
          protocol_version: 2,
          required_protocol_version: 3,
          upgrade_required: false,
        }),
      ),
    ).toBe(true);

    expect(
      formatCuaHelperUpgradeNotice(
        makeHelper({
          protocol_version: 2,
          required_protocol_version: 3,
          upgrade_required: true,
        }),
      ),
    ).toContain("protocol v2, requires v3");
    expect(
      formatCuaHelperUpgradeNotice(
        makeHelper({
          protocol_version: null,
          required_protocol_version: 3,
          upgrade_required: true,
        }),
      ),
    ).toContain("requires protocol v3");
    expect(formatCuaHelperUpgradeNotice(makeHelper())).toContain("outdated");
  });
});
