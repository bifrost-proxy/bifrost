import { useEffect, useLayoutEffect, useState, useCallback, type CSSProperties } from "react";
import {
  BrowserRouter,
  HashRouter,
  Routes,
  Route,
  Navigate,
  useLocation,
  useNavigate,
} from "react-router-dom";
import { ConfigProvider, Modal, Steps, App as AntApp, message, theme, Typography, Button, Space } from "antd";
import AppLayout from "./components/Layout";
import BifrostFileDropZone from "./components/BifrostFileDropZone";
import { importBifrostFileContent } from "./components/BifrostFileDropZone";
import PendingAuthModal from "./components/PendingAuthModal";
import PendingIpTlsModal from "./components/PendingIpTlsModal";
import PairingApprovalModal from "./components/PairingApprovalModal";
import AutomationOnboardingModal from "./components/AutomationOnboardingModal";
import Rules from "./pages/Rules";
import Traffic from "./pages/Traffic";
import TrafficDetailPage from "./pages/TrafficDetailPage";
import Replay from "./pages/Replay";
import Activity from "./pages/Activity";
import Observe from "./pages/Observe";
import ViewPreview from "./pages/ViewPreview";
import Plugins from "./pages/Plugins";
import Toolbox from "./pages/Toolbox";
import VpnClient from "./pages/VpnClient";
import PolicyCenter from "./pages/Policy";
import AutomationPanel from "./pages/Automation";
import RemoteInvokePage from "./pages/RemoteInvoke";
import Settings from "./pages/Settings";
import SyncLogin from "./pages/SyncLogin";
import Login from "./pages/Login";
import Values from "./pages/Values";
import Scripts from "./pages/Scripts";
import AI from "./pages/AI";
import Groups from "./pages/Groups";
import GroupDetail from "./pages/Groups/GroupDetail";
import Notifications from "./pages/Notifications";
import DevTools from "./pages/DevTools";
import { ToolboxToolLayout } from "./components/ToolboxBreadcrumb";
import {
  DESKTOP_HANDOFF_COMPLETE_EVENT,
  DESKTOP_OPEN_REQUEST_EVENT,
  getPendingDesktopOpenRequests,
  getDesktopRuntime,
  listenDesktopEvent,
  openExternalUrl,
  startDesktopCore,
  type DesktopRuntimeInfo,
} from "./desktop/tauri";
import { resolveDesktopOpenTarget } from "./desktop/openTarget";
import { getCliInstallStatus, installCliFromDesktop, type CliInstallStatus } from "./api/system";
import type { DesktopOpenRequest } from "./desktop/tauri";
import { useThemeStore, initThemeListener } from "./stores/useThemeStore";
import { useGlobalDataSync } from "./hooks/useGlobalDataSync";
import { useEditorCompletion } from "./hooks/useEditorCompletion";
import { useForceRefreshStore } from "./stores/useForceRefreshStore";
import { useDesktopCoreStore } from "./stores/useDesktopCoreStore";
import AdminAuthGate from "./components/AdminAuthGate";
import { initDesktopEditEventListener } from "./components/MonacoDesktopCommands";
import {
  getDesktopPlatform,
  getAdminPrefix,
  initializeDesktopRuntime,
  isDesktopShell,
  setDesktopProxyPort,
} from "./runtime";
import { isConnectionIssueError } from "./api/client";
import { useAntdLocale } from "./i18n/antd";
import { useI18n } from "./i18n";
import { installViewportManager } from "./components/Layout/viewportManager";

const CLI_DOCS_URL = "https://bifrost-proxy.github.io/getting-started/desktop";

export default function App() {
  const [desktopPlatform, setDesktopPlatform] = useState(getDesktopPlatform());

  useEffect(() => {
    void initializeDesktopRuntime().finally(() => {
      setDesktopPlatform(getDesktopPlatform());
    });
    if (isDesktopShell()) {
      initDesktopEditEventListener();
    }
  }, []);

  return <AppShell desktopPlatform={desktopPlatform} />;
}

function AppShell({ desktopPlatform }: { desktopPlatform: ReturnType<typeof getDesktopPlatform> }) {
  const resolvedTheme = useThemeStore((state) => state.resolvedTheme);
  const antdLocale = useAntdLocale();
  const { t } = useI18n();
  const forceRefreshVisible = useForceRefreshStore((s) => s.visible);
  const forceRefreshReason = useForceRefreshStore((s) => s.reason);
  const desktopCoreVisible = useDesktopCoreStore((state) => state.visible);
  const desktopCorePhase = useDesktopCoreStore((state) => state.phase);
  const desktopCoreTargetPort = useDesktopCoreStore((state) => state.targetPort);
  const desktopCoreDetail = useDesktopCoreStore((state) => state.detail);
  const hideDesktopCore = useDesktopCoreStore((state) => state.hide);

  useEffect(() => {
    const cleanup = initThemeListener();
    return cleanup;
  }, []);

  useLayoutEffect(() => {
    return installViewportManager({ applyToDom: !isDesktopShell() });
  }, []);

  const holderRender = useCallback(
    (children: React.ReactNode) => (
      <ConfigProvider
        locale={antdLocale}
        theme={{
          algorithm:
            resolvedTheme === "dark"
              ? theme.darkAlgorithm
              : theme.defaultAlgorithm,
          token: {
            colorPrimary: "#1677ff",
            borderRadius: 6,
          },
        }}
      >
        <AntApp>{children}</AntApp>
      </ConfigProvider>
    ),
    [resolvedTheme, antdLocale],
  );

  useEffect(() => {
    ConfigProvider.config({ holderRender });
  }, [holderRender]);

  useEffect(() => {
    message.config({ maxCount: 1, top: 24 });
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", resolvedTheme);
  }, [resolvedTheme]);

  useEffect(() => {
    document.documentElement.setAttribute(
      "data-platform",
      isDesktopShell() ? "desktop" : "web",
    );
    if (isDesktopShell()) {
      document.documentElement.setAttribute("data-desktop-platform", desktopPlatform);
    } else {
      document.documentElement.removeAttribute("data-desktop-platform");
    }
  }, [desktopPlatform]);

  const overlayStyles =
    resolvedTheme === "dark"
      ? {
          mask: {
            background: "rgba(4, 8, 14, 0.52)",
            backdropFilter: "blur(20px) saturate(1.08)",
          },
          container: {
            background: "rgba(14, 19, 31, 0.76)",
            backdropFilter: "blur(24px) saturate(1.06)",
            border: "1px solid rgba(148, 163, 184, 0.14)",
            boxShadow: "0 30px 96px rgba(0, 0, 0, 0.5)",
          },
          header: {
            background: "transparent",
            borderBottom: "1px solid rgba(148, 163, 184, 0.08)",
          },
          body: {
            paddingTop: 8,
          },
        }
      : {
          mask: {
            background: "rgba(242, 246, 252, 0.26)",
            backdropFilter: "blur(18px) saturate(1.1)",
          },
          container: {
            background: "rgba(255, 255, 255, 0.74)",
            backdropFilter: "blur(22px) saturate(1.12)",
            border: "1px solid rgba(255, 255, 255, 0.28)",
            boxShadow: "0 24px 80px rgba(15, 23, 42, 0.12)",
          },
          header: {
            background: "transparent",
            borderBottom: "none",
          },
          body: {
            paddingTop: 4,
          },
        };

  return (
    <ConfigProvider
      locale={antdLocale}
      theme={{
        algorithm:
          resolvedTheme === "dark"
            ? theme.darkAlgorithm
            : theme.defaultAlgorithm,
        token: {
          colorPrimary: "#1677ff",
          borderRadius: 6,
        },
      }}
    >
      <AntApp>
        {isDesktopShell() ? (
          <DesktopStartupGate resolvedTheme={resolvedTheme} />
        ) : null}
        {isDesktopShell() && desktopPlatform === "macos" ? (
          <DesktopTransitionMask resolvedTheme={resolvedTheme} />
        ) : null}
        {isDesktopShell() ? <DesktopExternalOpenBridge /> : null}
        <Modal
          open={desktopCoreVisible}
          title={
            desktopCorePhase === "error"
              ? t("app.core.errorTitle")
              : desktopCorePhase === "booting"
                ? t("app.core.connectingTitle")
                : t("app.core.switchingPortTitle")
          }
          closable={desktopCorePhase === "error"}
          maskClosable={desktopCorePhase === "error"}
          keyboard={desktopCorePhase === "error"}
          okText={desktopCorePhase === "error" ? t("common.close") : undefined}
          cancelButtonProps={{ style: { display: "none" } }}
          onOk={hideDesktopCore}
          onCancel={hideDesktopCore}
          footer={desktopCorePhase === "error" ? undefined : null}
          centered
          width={Math.min(
            720,
            Math.max(560, Math.floor(window.innerWidth * 0.42)),
          )}
          zIndex={1000}
          styles={overlayStyles}
        >
          <Typography.Paragraph>
            {desktopCorePhase === "booting"
              ? t("app.core.waitingDescription")
              : desktopCoreTargetPort
                ? t("app.core.switchingPortDescription", { port: desktopCoreTargetPort })
                : t("app.core.updatingListenerDescription")}
          </Typography.Paragraph>
          <Steps
            size="small"
            style={
              resolvedTheme === "dark"
                ? ({
                    ["--ant-color-text" as string]: "rgba(241, 245, 249, 0.92)",
                    ["--ant-color-text-description" as string]:
                      "rgba(148, 163, 184, 0.92)",
                    ["--ant-color-primary" as string]: "#7dd3fc",
                    ["--ant-color-split" as string]:
                      "rgba(148, 163, 184, 0.16)",
                  } as CSSProperties)
                : undefined
            }
            current={
              desktopCorePhase === "booting"
                ? 0
                : desktopCorePhase === "saving"
                  ? 0
                  : desktopCorePhase === "restarting"
                    ? 1
                    : desktopCorePhase === "reconnecting"
                      ? 2
                      : 1
            }
            status={desktopCorePhase === "error" ? "error" : "process"}
            items={[
              {
                title:
                  desktopCorePhase === "booting"
                    ? t("app.core.stepWaitForCore")
                    : t("app.core.stepSaveConfig"),
              },
              { title: t("app.core.stepRebindPort") },
              { title: t("app.core.stepReconnectUi") },
            ]}
          />
          <Typography.Paragraph
            type={desktopCorePhase === "error" ? "danger" : "secondary"}
            style={{ marginTop: 16, marginBottom: 0 }}
          >
            {desktopCoreDetail}
          </Typography.Paragraph>
        </Modal>
        <Modal
          open={forceRefreshVisible}
          title={t("app.disconnected.title")}
          closable={false}
          maskClosable={false}
          keyboard={false}
          okText={t("app.disconnected.refreshPage")}
          cancelButtonProps={{ style: { display: "none" } }}
          onOk={() => {
            window.location.reload();
          }}
        >
          <Typography.Paragraph>
            {t("app.disconnected.description")}
          </Typography.Paragraph>
          {forceRefreshReason ? (
            <Typography.Paragraph type="secondary">
              {t("app.disconnected.reason", { reason: forceRefreshReason })}
            </Typography.Paragraph>
          ) : null}
          <Typography.Paragraph type="secondary">
            {t("app.disconnected.refreshHint")}
          </Typography.Paragraph>
        </Modal>
        {isDesktopShell() ? (
          <HashRouter>
            <AppRoutes />
          </HashRouter>
        ) : (
          <BrowserRouter basename={getAdminPrefix()}>
            <AppRoutes />
          </BrowserRouter>
        )}
      </AntApp>
    </ConfigProvider>
  );
}

function AppRoutes() {
  return (
    <BifrostFileDropZone>
      <GlobalRouteEffects />
      <DesktopOpenRequestBridge />
      <PendingAuthModal />
      <PendingIpTlsModal />
      <PairingApprovalModal />
      <AutomationOnboardingModal />
      <Routes>
        <Route path="/login" element={<Login />} />
        <Route path="/sync-login" element={<SyncLogin />} />
        <Route path="/traffic/detail" element={<TrafficDetailPage />} />
        <Route
          path="/"
          element={
            <AdminAuthGate>
              <AppLayout />
            </AdminAuthGate>
          }
        >
          <Route index element={<Navigate to="/activity" replace />} />
          <Route path="activity" element={<Activity />} />
          <Route path="traffic" element={<Traffic />} />
          <Route path="rules" element={<Rules />} />
          <Route path="observe" element={<Observe />} />
          <Route path="toolbox" element={<Toolbox />} />
          <Route path="plugins/:instance?/:view?" element={<Plugins />} />
          <Route
            path="view-preview"
            element={
              <ToolboxToolLayout titleKey="toolbox.tool.viewPreview.title" scroll="page">
                <ViewPreview />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="replay"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.replay.title"
                scroll="panel"
              >
                <Replay />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="vpn-client"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.vpnClient.title"
                scroll="page"
                padded
              >
                <VpnClient />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="policy"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.policy.title"
                scroll="panel"
                padded
              >
                <PolicyCenter />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="remote-invoke"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.remoteInvoke.title"
                scroll="page"
                padded
              >
                <RemoteInvokePage />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="automation"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.automation.title"
                scroll="page"
                padded
              >
                <AutomationPanel />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="values"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.values.title"
                scroll="panel"
              >
                <Values />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="scripts"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.scripts.title"
                scroll="panel"
              >
                <Scripts />
              </ToolboxToolLayout>
            }
          />
          <Route path="ai/*" element={<AI />} />
          <Route
            path="devtools"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.devtools.title"
                scroll="panel"
              >
                <DevTools />
              </ToolboxToolLayout>
            }
          />
          <Route
            path="devtools/:pageId"
            element={
              <ToolboxToolLayout
                titleKey="toolbox.tool.devtools.title"
                scroll="panel"
              >
                <DevTools />
              </ToolboxToolLayout>
            }
          />
          <Route path="groups" element={<Groups />} />
          <Route path="groups/:id" element={<GroupDetail />} />
          <Route path="notifications" element={<Notifications />} />
          <Route path="settings" element={<Settings />} />
        </Route>
      </Routes>
    </BifrostFileDropZone>
  );
}

type CliGatePhase = "checking" | "missing" | "installing" | "installed" | "dismissed" | "error";

function DesktopStartupGate({ resolvedTheme }: { resolvedTheme: "light" | "dark" }) {
  const [runtime, setRuntime] = useState<DesktopRuntimeInfo | null>(null);
  const [runtimeError, setRuntimeError] = useState<string | null>(null);
  const [startingCore, setStartingCore] = useState(false);
  const [cliStatus, setCliStatus] = useState<CliInstallStatus | null>(null);
  const [cliPhase, setCliPhase] = useState<CliGatePhase>("checking");
  const [cliError, setCliError] = useState<string | null>(null);
  const { t } = useI18n();

  const refreshRuntime = useCallback(async () => {
    try {
      const next = await getDesktopRuntime();
      setRuntime(next);
      setRuntimeError(null);
      if (next.startupReady) {
        setDesktopProxyPort(next.proxyPort);
      }
      return next;
    } catch (error) {
      const message = error instanceof Error ? error.message : t("app.startup.readRuntimeFailed");
      setRuntimeError(message);
      return null;
    }
  }, [t]);

  const refreshCliStatus = useCallback(async () => {
    try {
      const status = await getCliInstallStatus();
      setCliStatus(status);
      setCliError(null);
      setCliPhase(status.installed ? "dismissed" : "missing");
    } catch (error) {
      setCliError(error instanceof Error ? error.message : t("app.startup.checkCliFailed"));
      setCliPhase("error");
    }
  }, [t]);

  useEffect(() => {
    let cancelled = false;
    const tick = async () => {
      const next = await refreshRuntime();
      if (cancelled) {
        return;
      }
      if (next?.startupReady && cliPhase === "checking") {
        await refreshCliStatus();
      }
    };
    void tick();
    const timer = window.setInterval(() => {
      void tick();
    }, 3000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [cliPhase, refreshCliStatus, refreshRuntime]);

  const handleStartCore = useCallback(async () => {
    setStartingCore(true);
    try {
      const next = await startDesktopCore();
      setRuntime(next);
      setRuntimeError(null);
      setDesktopProxyPort(next.proxyPort);
      if (next.startupReady) {
        message.success(t("app.startup.serviceStarted"));
        if (cliPhase === "checking") {
          await refreshCliStatus();
        }
      }
    } catch (error) {
      setRuntimeError(error instanceof Error ? error.message : t("app.startup.startServiceFailed"));
    } finally {
      setStartingCore(false);
    }
  }, [cliPhase, refreshCliStatus, t]);

  const handleInstallCli = useCallback(async () => {
    setCliPhase("installing");
    setCliError(null);
    try {
      const status = await installCliFromDesktop({ install_skills: true });
      setCliStatus(status);
      if (status.installed) {
        setCliPhase("installed");
        message.success(t("app.startup.cliInstalledMessage"));
      } else {
        setCliPhase("missing");
      }
    } catch (error) {
      if (isConnectionIssueError(error)) {
        setCliError(t("app.startup.coreRestartedDuringInstall"));
        setCliPhase("checking");
        const nextRuntime = await refreshRuntime();
        if (nextRuntime?.startupReady) {
          await refreshCliStatus();
        }
        return;
      }
      setCliError(error instanceof Error ? error.message : t("app.startup.installCliFailed"));
      setCliPhase("error");
    }
  }, [refreshCliStatus, refreshRuntime, t]);

  const openCliDocs = useCallback(() => {
    window.open(CLI_DOCS_URL, "_blank", "noopener,noreferrer");
  }, []);

  const coreNeedsAttention = Boolean(runtime?.startupError) || Boolean(runtimeError);
  if (coreNeedsAttention) {
    return (
      <DesktopBlockingOverlay
        resolvedTheme={resolvedTheme}
        title={t("app.startup.startServiceTitle")}
        description={t("app.startup.startServiceDescription")}
        detail={runtime?.startupError || runtimeError || t("app.startup.serviceNotRunning")}
        actions={
          <Button type="primary" size="large" loading={startingCore} onClick={handleStartCore}>
            {t("app.startup.startServiceTitle")}
          </Button>
        }
      />
    );
  }

  if (cliPhase === "missing" || cliPhase === "installing" || cliPhase === "installed" || cliPhase === "error") {
    return (
      <DesktopBlockingOverlay
        resolvedTheme={resolvedTheme}
        title={cliPhase === "installed" ? t("app.startup.cliInstalledTitle") : t("app.startup.installCliTitle")}
        description={
          cliPhase === "installed"
            ? t("app.startup.cliReadyDescription")
            : t("app.startup.installCliDescription")
        }
        detail={
          cliPhase === "error"
            ? cliError || t("app.startup.cliInstallFailed")
            : cliPhase === "installed"
              ? cliStatus?.skills_message || t("app.startup.installCompleted")
              : cliStatus?.path_hint || t("app.startup.cliNotInPath")
        }
        actions={
          cliPhase === "installed" ? (
            <Space>
              <Button size="large" onClick={openCliDocs}>
                {t("app.startup.openDocs")}
              </Button>
              <Button type="primary" size="large" onClick={() => setCliPhase("dismissed")}>
                {t("common.done")}
              </Button>
            </Space>
          ) : (
            <Space>
              <Button size="large" onClick={() => setCliPhase("dismissed")}>
                {t("app.startup.later")}
              </Button>
              <Button
                type="primary"
                size="large"
                loading={cliPhase === "installing"}
                onClick={handleInstallCli}
              >
                {t("app.startup.installCli")}
              </Button>
            </Space>
          )
        }
      />
    );
  }

  return null;
}

function DesktopBlockingOverlay({
  resolvedTheme,
  title,
  description,
  detail,
  actions,
}: {
  resolvedTheme: "light" | "dark";
  title: string;
  description: string;
  detail?: string | null;
  actions: React.ReactNode;
}) {
  const dark = resolvedTheme === "dark";
  return (
    <div
      style={{
        position: "fixed",
        inset: 0,
        zIndex: 1400,
        display: "grid",
        placeItems: "center",
        padding: 24,
        background: dark ? "rgba(5, 10, 18, 0.86)" : "rgba(244, 248, 252, 0.88)",
        backdropFilter: "blur(18px) saturate(1.08)",
      }}
    >
      <div
        style={{
          width: "min(560px, 100%)",
          padding: 28,
          borderRadius: 8,
          background: dark ? "rgba(15, 23, 42, 0.92)" : "rgba(255, 255, 255, 0.94)",
          border: dark ? "1px solid rgba(148, 163, 184, 0.18)" : "1px solid rgba(15, 23, 42, 0.08)",
          boxShadow: dark ? "0 32px 96px rgba(0, 0, 0, 0.52)" : "0 28px 88px rgba(15, 23, 42, 0.16)",
        }}
      >
        <Typography.Title level={3} style={{ marginTop: 0 }}>
          {title}
        </Typography.Title>
        <Typography.Paragraph style={{ fontSize: 15 }}>
          {description}
        </Typography.Paragraph>
        {detail ? (
          <Typography.Paragraph type="secondary" style={{ marginBottom: 24 }}>
            {detail}
          </Typography.Paragraph>
        ) : null}
        {actions}
      </div>
    </div>
  );
}

function GlobalRouteEffects() {
  const location = useLocation();
  const trafficEnabled =
    location.pathname === "/activity" ||
    location.pathname === "/traffic" ||
    location.pathname === "/traffic/detail";

  useGlobalDataSync({ trafficEnabled });
  useEditorCompletion();

  return null;
}

function DesktopExternalOpenBridge() {
  useEffect(() => {
    if (!isDesktopShell()) {
      return;
    }

    const originalOpen = window.open;
    window.open = ((url?: string | URL, target?: string, features?: string) => {
      const rawUrl = typeof url === "string" ? url : url?.toString();
      const resolved = rawUrl ? resolveDesktopOpenTarget(rawUrl) : null;
      if (resolved) {
        void openExternalUrl(resolved).catch((error) => {
          console.error("[desktop-runtime] Failed to open external URL.", error);
        });
        return null;
      }
      return originalOpen.call(window, url, target, features);
    }) as typeof window.open;

    const handleClick = (event: MouseEvent) => {
      if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
        return;
      }

      const anchor = (event.target as Element | null)?.closest?.("a[href]") as HTMLAnchorElement | null;
      if (!anchor) {
        return;
      }

      const resolved = resolveDesktopOpenTarget(anchor.getAttribute("href") ?? "");
      if (!resolved) {
        return;
      }

      event.preventDefault();
      void openExternalUrl(resolved).catch((error) => {
        console.error("[desktop-runtime] Failed to open clicked URL.", error);
      });
    };

    document.addEventListener("click", handleClick, true);
    return () => {
      window.open = originalOpen;
      document.removeEventListener("click", handleClick, true);
    };
  }, []);

  return null;
}

function DesktopOpenRequestBridge() {
  const navigate = useNavigate();

  useEffect(() => {
    if (!isDesktopShell()) {
      return;
    }

    let cancelled = false;

    const handleRequest = async (request: DesktopOpenRequest) => {
      if (cancelled) {
        return;
      }

      if (request.kind === "route") {
        navigate(request.route);
        return;
      }

      if (request.kind === "bifrostFile") {
        await importBifrostFileContent(request.content, request.filename, navigate);
      }
    };

    const drainPending = async (fallback?: unknown) => {
      try {
        const pending = await getPendingDesktopOpenRequests();
        const requests =
          pending.length > 0 ? pending : normalizeDesktopOpenPayload(fallback);
        for (const request of requests) {
          await handleRequest(request);
        }
      } catch (error) {
        console.error("[desktop-runtime] Failed to handle desktop open request.", error);
      }
    };

    void drainPending();
    let detach: (() => void | Promise<void>) | null = null;
    void listenDesktopEvent(DESKTOP_OPEN_REQUEST_EVENT, (event) => {
      void drainPending(event.payload);
    })
      .then((unlisten) => {
        if (cancelled) {
          void unlisten();
          return;
        }
        detach = unlisten;
      })
      .catch((error) => {
        console.error("[desktop-runtime] Failed to subscribe to open requests.", error);
      });

    return () => {
      cancelled = true;
      if (detach) {
        void detach();
      }
    };
  }, [navigate]);

  return null;
}

function normalizeDesktopOpenPayload(payload: unknown): DesktopOpenRequest[] {
  if (!payload || typeof payload !== "object") {
    return [];
  }
  const candidate = payload as Partial<DesktopOpenRequest>;
  if (candidate.kind === "route" && typeof candidate.route === "string") {
    return [candidate as DesktopOpenRequest];
  }
  if (
    candidate.kind === "bifrostFile" &&
    typeof candidate.filename === "string" &&
    typeof candidate.content === "string"
  ) {
    return [candidate as DesktopOpenRequest];
  }
  return [];
}

function DesktopTransitionMask({ resolvedTheme }: { resolvedTheme: "light" | "dark" }) {
  const [transitionMaskPhase, setTransitionMaskPhase] = useState<
    "visible" | "exiting" | "hidden"
  >("visible");

  useEffect(() => {
    let cancelled = false;
    let exitTimer = 0;
    let fallbackTimer = 0;
    let detach: (() => void | Promise<void>) | null = null;

    const hideMask = () => {
      if (cancelled) {
        return;
      }

      setTransitionMaskPhase((phase) => {
        if (phase === "hidden" || phase === "exiting") {
          return phase;
        }
        return "exiting";
      });
      if (exitTimer) {
        window.clearTimeout(exitTimer);
      }
      exitTimer = window.setTimeout(() => {
        if (!cancelled) {
          setTransitionMaskPhase("hidden");
        }
      }, 220);
    };

    void getDesktopRuntime()
      .then((runtime) => {
        if (runtime.handoffCompleted) {
          hideMask();
        }
      })
      .catch((error) => {
        console.error("[desktop-runtime] Failed to read handoff snapshot.", error);
      });

    void listenDesktopEvent(DESKTOP_HANDOFF_COMPLETE_EVENT, () => {
      hideMask();
    })
      .then((unlisten) => {
        if (cancelled) {
          void unlisten();
          return;
        }
        detach = unlisten;
      })
      .catch((error) => {
        console.error("[desktop-runtime] Failed to subscribe to handoff completion.", error);
        setTransitionMaskPhase("hidden");
      });

    fallbackTimer = window.setTimeout(() => {
      hideMask();
    }, 1500);

    return () => {
      cancelled = true;
      if (exitTimer) {
        window.clearTimeout(exitTimer);
      }
      if (fallbackTimer) {
        window.clearTimeout(fallbackTimer);
      }
      if (detach) {
        void detach();
      }
    };
  }, []);

  if (transitionMaskPhase === "hidden") {
    return null;
  }

  return (
    <div
      aria-hidden="true"
      style={{
        position: "fixed",
        inset: 0,
        zIndex: 1001,
        pointerEvents: "none",
        opacity: transitionMaskPhase === "exiting" ? 0 : 1,
        transition: "opacity 220ms ease",
        background:
          resolvedTheme === "dark"
            ? "linear-gradient(180deg, rgba(8, 14, 22, 0.90), rgba(8, 14, 22, 0.82))"
            : "linear-gradient(180deg, rgba(239, 244, 250, 0.94), rgba(239, 244, 250, 0.88))",
        backdropFilter: "blur(20px) saturate(1.04)",
      }}
    />
  );
}
