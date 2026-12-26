import { useCallback, useEffect, useRef, useState } from "react";
import { message } from "antd";
import {
  getAutomationStatus,
  getCuaHelperStatus,
  launchCuaHelperApp,
  openAutomationPermission,
  type AutomationStatusReport,
} from "../api/remoteInvoke";
import {
  PERMISSION_REFRESH_POLL_INTERVAL_MS,
  PERMISSION_REFRESH_POLL_MAX_ATTEMPTS,
  formatPermissionOpenFeedback,
  isPermissionGranted,
} from "../utils/automationPermissions";

type Request = { id: string };
const SCREEN_RECORDING_RESUME_MS = 120_000;

export function useAutomationPermissions(active: boolean) {
  const [report, setReport] = useState<AutomationStatusReport | null>(null);
  const [opening, setOpening] = useState<Request | null>(null);
  const [pending, setPending] = useState<Request | null>(null);
  const sequence = useRef(0);
  const lastApplied = useRef(0);
  const currentRequest = useRef<Request | null>(null);
  const resumeUntil = useRef(0);

  const refreshStatusOnly =
    useCallback(async (): Promise<AutomationStatusReport> => {
      const seq = ++sequence.current;
      const data = { ...(await getAutomationStatus()) };
      // A single snapshot keeps the selected carrier and its badges in sync.
      if (data.permissions.platform === "macos" && !data.cua_helper) {
        data.cua_helper = await getCuaHelperStatus().catch(() => undefined);
      }
      // Older servers report the CLI/desktop process in the top-level status.
      // Derive the GUI readiness from the same live helper as the permission rows.
      if (data.permissions.platform === "macos") {
        const request = currentRequest.current;
        // macOS can quit the Helper when applying Screen Recording consent.
        // Resume the existing signed bundle once, without installing or resetting.
        if (
          request &&
          Date.now() < resumeUntil.current &&
          seq === sequence.current &&
          data.cua_helper?.installed &&
          !data.cua_helper.running
        ) {
          resumeUntil.current = 0;
          setOpening(request);
          try {
            await launchCuaHelperApp();
            if (currentRequest.current === request)
              return await refreshStatusOnly();
          } catch {
            if (currentRequest.current === request) {
              message.warning(
                "Screen Recording changed. Launch the helper to check access.",
              );
            }
          } finally {
            if (currentRequest.current === request) setOpening(null);
          }
        }
        const h = data.cua_helper;
        if (
          seq === sequence.current &&
          request &&
          h?.running &&
          h.screen_recording_granted
        ) {
          resumeUntil.current = 0;
        }
        data.permissions = {
          ...data.permissions,
          computer_use_ready: Boolean(
            h?.running && h.accessibility_trusted && h.screen_recording_granted,
          ),
        };
      }
      if (seq > lastApplied.current) {
        lastApplied.current = seq;
        setReport(data);
        setPending((request) =>
          request &&
          (!data.cua_helper?.running ||
            isPermissionGranted(data, data.cua_helper, request.id, "helper"))
            ? null
            : request,
        );
      }
      return data;
    }, []);

  useEffect(() => {
    if (!active) {
      setPending(null);
      setOpening(null);
      return;
    }
    // The user may spend much longer in System Settings than the polling window.
    const refresh = () => {
      if (!document.hidden) void refreshStatusOnly().catch(() => {});
    };
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      currentRequest.current = null;
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [active, refreshStatusOnly]);

  useEffect(() => {
    if (!active || !pending) return;
    let attempts = 0;
    let inFlight = false;
    const timer = window.setInterval(async () => {
      if (inFlight) return;
      inFlight = true;
      if (
        ++attempts >= PERMISSION_REFRESH_POLL_MAX_ATTEMPTS &&
        Date.now() >= resumeUntil.current
      )
        window.clearInterval(timer);
      await refreshStatusOnly().catch(() => {});
      inFlight = false;
    }, PERMISSION_REFRESH_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [active, pending, refreshStatusOnly]);

  const authorize = async (id: string, settingsOnly = false) => {
    if (opening) return;
    if (settingsOnly) {
      setOpening({ id });
      try {
        await openAutomationPermission(id, "helper", true);
      } catch (error) {
        message.error(
          error instanceof Error
            ? error.message
            : "Failed to open System Settings",
        );
      } finally {
        setOpening(null);
      }
      return;
    }
    const request: Request = { id };
    const mayQuit =
      id === "screen_recording" &&
      report?.cua_helper?.running &&
      !report.cua_helper.screen_recording_granted;
    resumeUntil.current = 0;
    currentRequest.current = request;
    setOpening(request);
    setPending(null);
    try {
      await openAutomationPermission(id, "helper");
      if (currentRequest.current !== request) return;
      if (mayQuit)
        resumeUntil.current = Date.now() + SCREEN_RECORDING_RESUME_MS;
      setPending(request);
      const data = await refreshStatusOnly().catch(() => null);
      if (currentRequest.current !== request) return;
      const granted = isPermissionGranted(
        data,
        data?.cua_helper ?? null,
        id,
        "helper",
      );
      const feedback = formatPermissionOpenFeedback(id, "helper", granted);
      message[feedback.kind](feedback.text);
    } catch (err) {
      if (currentRequest.current === request) {
        message.error(
          err instanceof Error ? err.message : "Failed to open system settings",
        );
        void refreshStatusOnly().catch(() => {});
      }
    } finally {
      if (currentRequest.current === request) setOpening(null);
    }
  };

  const isOpening = (id: string) => opening?.id === id;
  const hint =
    opening && !pending
      ? "Preparing Bifrost Computer Use.app. Check for a macOS confirmation dialog."
      : pending
        ? `Waiting for ${pending.id === "accessibility" ? "Accessibility" : pending.id === "automation" ? "Automation" : "Screen Recording"} access. Respond to the macOS prompt first. If needed, open System Settings and enable Bifrost Computer Use.app.`
        : null;
  return {
    report,
    helperStatus: report?.cua_helper ?? null,
    refreshStatusOnly,
    authorize,
    isOpening,
    waitingFor: pending?.id,
    busy: Boolean(opening),
    hint,
  };
}
