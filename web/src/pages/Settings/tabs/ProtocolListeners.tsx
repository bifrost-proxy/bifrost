import { useCallback, useEffect, useRef, useState } from "react";
import { ApiOutlined, ReloadOutlined } from "@ant-design/icons";
import {
  Alert,
  Badge,
  Button,
  Card,
  Flex,
  InputNumber,
  Space,
  Switch,
  Table,
  Tag,
  Tooltip,
  Typography,
  message,
} from "antd";
import { useI18n } from "../../../i18n";
import {
  loadListeners,
  loadManagedListeners,
  protocols,
  transport,
  updateMainServerPort,
  updateManagedListener,
  type ManagedListenersState,
  type SocketInfo,
} from "../../../api/listeners";
import { getApiErrorPayload } from "../../../api/client";
import QuicDiagnostics from "./QuicDiagnostics";
import QuicConnectionsPanel from "./QuicConnectionsPanel";

interface ProtocolListenersProps {
  mainPort?: number;
  mainHost?: string;
  desktopMode?: boolean;
  desktopPlatform?: string;
  desktopExpectedProxyPort?: number | null;
  desktopProxyPort?: number | null;
  desktopPortDraft?: number;
  desktopPortSaving?: boolean;
  setDesktopPortDraft?: (port: number) => void;
  onApplyDesktopProxyPort?: () => void;
}

type ListenerRow =
  | {
      key: "main";
      isMain: true;
      protocol: "main";
      name: string;
      enabled: true;
      listening: true;
      port: number;
      transport: string;
      address: string;
      envOverride: false;
      socket?: undefined;
    }
  | {
      key: string;
      isMain: false;
      protocol: string;
      name: string;
      enabled: boolean;
      listening: boolean;
      port: number;
      transport: string;
      address: string | null;
      envOverride: boolean;
      socket?: SocketInfo;
    };

const DEFAULT_PORTS: Record<string, number> = {
  https: 8443,
  tuic: 8446,
  hysteria2: 8445,
  wireguard: 51820,
  trojan: 8444,
  ss: 8388,
};

export default function ProtocolListeners({
  mainPort,
  mainHost,
  desktopMode = false,
  desktopPlatform = "macos",
  desktopExpectedProxyPort = null,
  desktopProxyPort = null,
  desktopPortDraft,
  desktopPortSaving = false,
  setDesktopPortDraft,
  onApplyDesktopProxyPort,
}: ProtocolListenersProps) {
  const { locale, t } = useI18n();
  const l = useCallback(
    (en: string, zh: string) => (locale === "zh-CN" ? zh : en),
    [locale],
  );
  const [sockets, setSockets] = useState<SocketInfo[]>();
  const [managed, setManaged] = useState<ManagedListenersState | null>(null);
  const [draftPorts, setDraftPorts] = useState<Record<string, number>>({});
  const [mainDraft, setMainDraft] = useState<number>(mainPort ?? 9900);
  const [mainSaving, setMainSaving] = useState(false);
  const [rowBusy, setRowBusy] = useState<Record<string, boolean>>({});
  const [actionError, setActionError] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const seq = useRef(0);

  const effectiveMainPort =
    desktopMode
      ? (desktopProxyPort ?? mainPort ?? managed?.main_port ?? 9900)
      : (mainPort ?? managed?.main_port ?? 9900);

  useEffect(() => {
    if (!desktopMode && effectiveMainPort > 0) {
      setMainDraft(effectiveMainPort);
    }
  }, [desktopMode, effectiveMainPort]);

  const syncManagedDrafts = useCallback((next: ManagedListenersState) => {
    setManaged(next);
    setDraftPorts((prev) => {
      const updated = { ...prev };
      for (const item of next.listeners) {
        if (updated[item.protocol] === undefined) {
          updated[item.protocol] = item.port;
        }
      }
      return updated;
    });
  }, []);

  const refresh = useCallback(async (manual = false) => {
    const id = ++seq.current;
    if (manual) setBusy(true);
    try {
      const [nextSockets, nextManaged] = await Promise.all([
        loadListeners(),
        loadManagedListeners().catch(() => null),
      ]);
      if (id === seq.current) {
        setSockets(nextSockets);
        if (nextManaged) {
          setManaged(nextManaged);
          setDraftPorts((prev) => {
            const updated = { ...prev };
            for (const item of nextManaged.listeners) {
              if (manual || updated[item.protocol] === undefined) {
                updated[item.protocol] = item.port;
              }
            }
            return updated;
          });
        }
        setFailed(false);
      }
    } catch {
      if (id === seq.current) {
        setSockets(undefined);
        setFailed(true);
      }
    } finally {
      if (id === seq.current) setBusy(false);
    }
  }, []);

  useEffect(() => {
    const invalidate = () => {
      seq.current += 1;
    };
    void refresh();
    const timer = setInterval(() => {
      if (!document.hidden) void refresh();
    }, 15000);
    return () => {
      invalidate();
      clearInterval(timer);
    };
  }, [refresh]);

  const applyManagedChange = useCallback(
    async (protocol: string, payload: { enabled?: boolean; port?: number }) => {
      setRowBusy((prev) => ({ ...prev, [protocol]: true }));
      setActionError(null);
      try {
        const next = await updateManagedListener({ protocol, ...payload });
        syncManagedDrafts(next);
        const updatedItem = next.listeners.find((i) => i.protocol === protocol);
        if (updatedItem) {
          setDraftPorts((prev) => ({ ...prev, [protocol]: updatedItem.port }));
        }
        const live = await loadListeners().catch(() => undefined);
        if (live) setSockets(live);
        message.success(
          payload.enabled === false
            ? l(`${protocols[protocol]} listener stopped`, `${protocols[protocol]} 监听已停止`)
            : payload.enabled === true
              ? l(`${protocols[protocol]} listener started`, `${protocols[protocol]} 监听已开启`)
              : l(`${protocols[protocol]} port updated`, `${protocols[protocol]} 端口已更新`),
        );
      } catch (err) {
        const msg = getApiErrorPayload(err).message;
        setActionError(msg);
        message.error(msg);
      } finally {
        setRowBusy((prev) => ({ ...prev, [protocol]: false }));
      }
    },
    [l, syncManagedDrafts],
  );

  const handleApplyCliMainPort = useCallback(async () => {
    if (!Number.isInteger(mainDraft) || mainDraft < 1 || mainDraft > 65535) {
      return;
    }
    if (mainDraft === effectiveMainPort) return;
    setMainSaving(true);
    setActionError(null);
    try {
      const res = await updateMainServerPort(mainDraft);
      message.success(
        res.actual_port === res.expected_port
          ? t("settings.msg.portMoved", { port: res.actual_port })
          : t("settings.msg.portBusySwitched", {
              expected: res.expected_port,
              port: res.actual_port,
            }),
      );
      if (typeof window !== "undefined" && window.location.port) {
        const url = new URL(window.location.href);
        url.port = String(res.actual_port);
        window.location.assign(url.toString());
      } else {
        void refresh(true);
      }
    } catch (err) {
      const msg = getApiErrorPayload(err).message;
      setActionError(msg);
      message.error(msg);
    } finally {
      setMainSaving(false);
    }
  }, [effectiveMainPort, mainDraft, refresh, t]);

  const manageable = managed?.manageable === true;
  const mainPortEditable = desktopMode
    ? typeof onApplyDesktopProxyPort === "function"
    : managed?.main_port_editable === true;

  const protocolRows: ListenerRow[] = Object.keys(protocols).map((protocol) => {
    const socket = sockets?.find((s) => s.protocol === protocol);
    const info = managed?.listeners.find((item) => item.protocol === protocol);
    return {
      key: protocol,
      isMain: false,
      protocol,
      name: protocols[protocol],
      enabled: info ? info.enabled : Boolean(socket),
      listening: Boolean(socket),
      port: socket?.port ?? info?.port ?? DEFAULT_PORTS[protocol] ?? 0,
      transport: transport[protocol],
      address: socket?.address ?? null,
      envOverride: info?.env_override ?? false,
      socket,
    };
  });

  const mainRow: ListenerRow = {
    key: "main",
    isMain: true,
    protocol: "main",
    name: l("Main Proxy (HTTP / SOCKS5)", "主代理 (HTTP / SOCKS5)"),
    enabled: true,
    listening: true,
    port: effectiveMainPort,
    transport: "TCP + UDP",
    address: mainHost || "127.0.0.1",
    envOverride: false,
  };

  const rows: ListenerRow[] = [mainRow, ...protocolRows];
  const activeCount = 1 + (sockets?.length ?? 0);

  const activeMainDraft = desktopMode
    ? (desktopPortDraft ?? desktopExpectedProxyPort ?? effectiveMainPort)
    : mainDraft;
  const mainExpectedPort = desktopMode
    ? (desktopExpectedProxyPort ?? effectiveMainPort)
    : effectiveMainPort;
  const mainDirty = activeMainDraft !== mainExpectedPort;
  const mainValid =
    Number.isInteger(activeMainDraft) &&
    activeMainDraft >= 1 &&
    activeMainDraft <= 65535;

  return (
    <Card
      size="small"
      data-testid="protocol-listeners"
      title={
        <Space>
          <ApiOutlined />
          {l("Protocol listeners", "协议监听")}
          {sockets && (
            <Typography.Text type="secondary">
              {activeCount} / {rows.length}
            </Typography.Text>
          )}
        </Space>
      }
      extra={
        <Button
          size="small"
          icon={<ReloadOutlined />}
          onClick={() => void refresh(true)}
          loading={busy}
        >
          {l("Refresh", "刷新")}
        </Button>
      }
    >
      <Flex vertical gap={10}>
        <Typography.Text type="secondary">
          {l(
            "Main proxy is always active and its port can be edited. Other protocol listeners can be toggled and configured individually. Listening on this server does not guarantee public access.",
            "主代理保持常驻不可停止，支持修改端口；其余协议监听可独立启停并修改端口。监听状态仅表示服务端已绑定端口，公网可达性取决于网络和防火墙。",
          )}
        </Typography.Text>
        {failed && (
          <Alert
            type="warning"
            showIcon
            title={l(
              "Unable to load listener status. Refresh to retry.",
              "无法读取监听状态，请刷新重试。",
            )}
          />
        )}
        {actionError && (
          <Alert
            type="error"
            showIcon
            closable
            onClose={() => setActionError(null)}
            title={actionError}
          />
        )}
        <Table
          size="small"
          pagination={false}
          dataSource={rows}
          rowKey="key"
          scroll={{ x: 890 }}
          loading={!sockets && !failed}
          columns={[
            {
              title: l("Protocol", "协议"),
              width: 210,
              render: (_, r) => (
                <Space size={6}>
                  <Typography.Text strong>{r.name}</Typography.Text>
                  {r.isMain && (
                    <Tag color="blue" style={{ marginInlineEnd: 0 }}>
                      {l("Core", "核心")}
                    </Tag>
                  )}
                </Space>
              ),
            },
            {
              title: l("Enabled", "启停"),
              width: 84,
              render: (_, r) => {
                if (r.isMain) {
                  return (
                    <Tooltip
                      title={l(
                        "Main proxy cannot be stopped",
                        "主代理不可停止，仅支持编辑端口",
                      )}
                    >
                      <Switch
                        size="small"
                        checked
                        disabled
                        data-testid="listener-switch-main"
                      />
                    </Tooltip>
                  );
                }
                const disabledReason = r.envOverride
                  ? l(
                      "Managed by environment variable",
                      "当前由环境变量控制，请移除对应环境变量后再切换",
                    )
                  : !manageable
                    ? l(
                        "Listener control unavailable in current runtime",
                        "当前运行环境不支持动态切换监听",
                      )
                    : undefined;
                const control = (
                  <Switch
                    size="small"
                    checked={r.enabled}
                    loading={Boolean(rowBusy[r.protocol])}
                    disabled={Boolean(disabledReason) || Boolean(rowBusy[r.protocol])}
                    data-testid={`listener-switch-${r.protocol}`}
                    onChange={(checked) => {
                      const draft = draftPorts[r.protocol] ?? r.port;
                      void applyManagedChange(r.protocol, {
                        enabled: checked,
                        port: checked ? draft : undefined,
                      });
                    }}
                  />
                );
                return disabledReason ? (
                  <Tooltip title={disabledReason}>{control}</Tooltip>
                ) : (
                  control
                );
              },
            },
            {
              title: l("Status", "状态"),
              width: 108,
              render: (_, r) => (
                <Badge
                  status={r.isMain || r.listening ? "success" : "default"}
                  text={
                    r.isMain
                      ? l("Listening", "监听中")
                      : !sockets
                        ? l("Unknown", "未知")
                        : r.listening
                          ? l("Listening", "监听中")
                          : l("Inactive", "未监听")
                  }
                />
              ),
            },
            {
              title: l("Port", "端口"),
              width: 190,
              render: (_, r) => {
                if (r.isMain) {
                  const saving = desktopMode ? desktopPortSaving : mainSaving;
                  const applyMain = desktopMode
                    ? onApplyDesktopProxyPort
                    : handleApplyCliMainPort;
                  return (
                    <Space.Compact size="small">
                      <InputNumber
                        size="small"
                        min={1}
                        max={65535}
                        precision={0}
                        controls={false}
                        style={{ width: 88 }}
                        disabled={!mainPortEditable || saving}
                        value={activeMainDraft}
                        status={mainDirty ? "warning" : undefined}
                        data-testid={
                          desktopMode
                            ? "settings-desktop-port-input"
                            : "listener-port-main"
                        }
                        onChange={(value) => {
                          const nextPort = Number(value ?? mainExpectedPort);
                          if (desktopMode && setDesktopPortDraft) {
                            setDesktopPortDraft(nextPort);
                          } else {
                            setMainDraft(nextPort);
                          }
                        }}
                        onPressEnter={() => {
                          if (mainPortEditable && mainDirty && mainValid && !saving) {
                            applyMain?.();
                          }
                        }}
                      />
                      <Button
                        size="small"
                        type={mainDirty ? "primary" : "default"}
                        loading={saving}
                        disabled={!mainPortEditable || !mainDirty || !mainValid}
                        onClick={() => applyMain?.()}
                        data-testid={
                          desktopMode
                            ? "settings-desktop-port-apply"
                            : "listener-apply-main"
                        }
                      >
                        {l("Apply", "应用")}
                      </Button>
                    </Space.Compact>
                  );
                }
                const draft = draftPorts[r.protocol] ?? r.port;
                const dirty = draft !== r.port;
                const valid =
                  Number.isInteger(draft) && draft >= 1 && draft <= 65535;
                const saving = Boolean(rowBusy[r.protocol]);
                const editable = manageable && !r.envOverride;
                if (!editable) {
                  return r.listening ? (
                    <Typography.Text code>{r.port}</Typography.Text>
                  ) : (
                    "—"
                  );
                }
                return (
                  <Space.Compact size="small">
                    <InputNumber
                      size="small"
                      min={1}
                      max={65535}
                      precision={0}
                      controls={false}
                      style={{ width: 88 }}
                      disabled={saving}
                      value={draft || null}
                      status={!valid ? "error" : dirty ? "warning" : undefined}
                      data-testid={`listener-port-${r.protocol}`}
                      onChange={(value) =>
                        setDraftPorts((prev) => ({
                          ...prev,
                          [r.protocol]: Number(value ?? 0),
                        }))
                      }
                      onPressEnter={() => {
                        if (dirty && valid && !saving) {
                          void applyManagedChange(r.protocol, { port: draft });
                        }
                      }}
                    />
                    <Button
                      size="small"
                      type={dirty ? "primary" : "default"}
                      loading={saving}
                      disabled={!dirty || !valid}
                      data-testid={`listener-apply-${r.protocol}`}
                      onClick={() =>
                        void applyManagedChange(r.protocol, { port: draft })
                      }
                    >
                      {l("Apply", "应用")}
                    </Button>
                  </Space.Compact>
                );
              },
            },
            {
              title: l("Transport", "传输"),
              width: 112,
              render: (_, r) => r.transport,
            },
            {
              title: l("Bind address", "监听地址"),
              render: (_, r) =>
                r.address ? (
                  <Typography.Text style={{ overflowWrap: "anywhere" }}>
                    {r.address}
                  </Typography.Text>
                ) : (
                  "—"
                ),
            },
            {
              title: l("Diagnostics", "诊断"),
              width: 132,
              render: (_, { socket }) =>
                socket &&
                (socket.protocol === "tuic" ||
                  socket.protocol === "hysteria2") ? (
                  <QuicDiagnostics
                    key={JSON.stringify([
                      socket.protocol,
                      socket.address,
                      socket.port,
                    ])}
                    socket={socket}
                  />
                ) : (
                  "—"
                ),
            },
          ]}
        />
        {desktopMode && (
          <Flex vertical gap={6}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {t("settings.proxy.portSummary", {
                platform: desktopPlatform,
                expected: desktopExpectedProxyPort ?? effectiveMainPort,
                actual: desktopProxyPort ?? effectiveMainPort,
              })}
            </Typography.Text>
            {desktopExpectedProxyPort !== null &&
              activeMainDraft !== desktopExpectedProxyPort && (
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {t("settings.proxy.pendingChange", {
                    from: desktopExpectedProxyPort,
                    to: activeMainDraft,
                  })}
                </Typography.Text>
              )}
            {desktopExpectedProxyPort !== null &&
              desktopProxyPort !== null &&
              desktopExpectedProxyPort !== desktopProxyPort && (
                <Alert
                  type="warning"
                  showIcon
                  message={t("settings.proxy.portMismatch", {
                    expected: desktopExpectedProxyPort,
                    actual: desktopProxyPort,
                  })}
                  description={t("settings.proxy.portMismatchDescription")}
                />
              )}
          </Flex>
        )}
        <QuicConnectionsPanel />
      </Flex>
    </Card>
  );
}
