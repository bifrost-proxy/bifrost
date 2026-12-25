import { useCallback, useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import { message } from "antd";
import {
  getSyncStatus,
  openSyncLogin,
  type SyncStatus,
} from "../../api/sync";
import {
  isConnectionIssueError,
  normalizeApiErrorMessage,
} from "../../api/client";
import { useSyncStore } from "../../stores/useSyncStore";
import { useDesktopCoreStore } from "../../stores/useDesktopCoreStore";
import { isDesktopShell } from "../../runtime";
import { useI18n } from "../../i18n";
import RemoteInvokeTab from "../Settings/tabs/RemoteInvokeTab";

export default function RemoteInvokePage() {
  const { t } = useI18n();
  const navigate = useNavigate();
  const [syncStatus, setSyncStatus] = useState<SyncStatus | null>(
    () => useSyncStore.getState().syncStatus,
  );
  const desktopCoreVisible = useDesktopCoreStore((state) => state.visible);
  const desktopCorePhase = useDesktopCoreStore((state) => state.phase);
  const suppressRestartErrors =
    isDesktopShell() &&
    desktopCoreVisible &&
    desktopCorePhase !== "idle" &&
    desktopCorePhase !== "error";

  const applySyncStatus = useCallback((status: SyncStatus) => {
    setSyncStatus(status);
    useSyncStore.getState().setSyncStatus(status);
  }, []);

  useEffect(() => {
    let stopped = false;
    const refresh = async () => {
      try {
        const status = await getSyncStatus();
        if (stopped) return;
        applySyncStatus(status);
      } catch (error) {
        if (!suppressRestartErrors && !isConnectionIssueError(error)) {
          console.error("Failed to fetch sync status");
        }
      }
    };

    void refresh();
    const timer = window.setInterval(() => {
      void refresh();
    }, 2_000);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [applySyncStatus, suppressRestartErrors]);

  const handleSyncSignIn = useCallback(async () => {
    try {
      const status = await openSyncLogin();
      applySyncStatus(status);
      message.success(t("settings.msg.remoteSignInOpened"));
    } catch (error) {
      message.error(
        normalizeApiErrorMessage(error, t("settings.msg.remoteSignInFailed")),
      );
    }
  }, [applySyncStatus, t]);

  return (
    <RemoteInvokeTab
      syncStatus={syncStatus}
      onGoToSyncTab={() => navigate("/settings?tab=general")}
      onSyncSignIn={handleSyncSignIn}
    />
  );
}
