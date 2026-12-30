import { useCallback, useEffect, useRef, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Card,
  Col,
  Descriptions,
  Empty,
  Popconfirm,
  Row,
  Select,
  Space,
  Spin,
  Typography,
} from "antd";
import { SafetyCertificateOutlined } from "@ant-design/icons";
import { isAxiosError } from "axios";
import ServiceCard from "./ServiceCard";
import ProfileImport from "./ProfileImport";
import { post } from "../../api/client";
import { useI18n } from "../../i18n";
import { isDesktopShell } from "../../runtime";
import LiveRules from "./LiveRules";
import PerformanceCenter from "./PerformanceCenter";
import Settings from "./Settings";
import {
  isLocal,
  type ManagerState,
  type Operation,
  type Selection,
  type Notice,
} from "./model";

export default function VpnClient() {
  const { t } = useI18n();
  if (!isDesktopShell() && !isLocal(location.hostname))
    return (
      <Alert
        type="info"
        showIcon
        message={t("vpnClient.remote")}
        data-testid="vpn-remote"
      />
    );
  return <Manager />;
}

function Manager() {
  const { t } = useI18n();
  const [state, setState] = useState<ManagerState>();
  const [unavailable, setUnavailable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState("");
  const [notice, setNotice] = useState<Notice>();
  const draft = useRef<() => Selection | null>(null);
  const lock = useRef(false);
  const revision = useRef(0);
  const lastSelection = useRef<string | undefined>(undefined);

  const refresh = useCallback(async (preferred?: string) => {
    const request = ++revision.current;
    try {
      const next = await post<ManagerState>("/vpn-client", { action: "state" });
      if (request !== revision.current) return;
      const current = next.selection?.profile;
      const scopeKey = JSON.stringify([next.system, current]);
      const changed = lastSelection.current !== scopeKey;
      lastSelection.current = scopeKey;
      setSelected((old) => {
        if (next.running) return current || "";
        if (preferred && next.profiles.some((p) => p.name === preferred))
          return preferred;
        if (!changed && next.profiles.some((p) => p.name === old)) return old;
        return current || next.profiles[0]?.name || "";
      });
      setState(next);
      setUnavailable(false);
    } catch {
      if (request === revision.current) setUnavailable(true);
    }
  }, []);
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      if (!lock.current && !document.hidden) await refresh();
      if (!stopped) timer = setTimeout(poll, 3000);
    }
    if (!unavailable) void poll();
    return () => {
      stopped = true;
      clearTimeout(timer);
      revision.current++;
    };
  }, [refresh, unavailable]);

  const run = async (work: () => Promise<void>) => {
    if (lock.current) return;
    lock.current = true;
    revision.current++;
    setBusy(true);
    setNotice(undefined);
    try {
      await work();
    } finally {
      lock.current = false;
      setBusy(false);
    }
  };
  const submit = (operation: Operation) =>
    run(async () => {
      const setup = operation.action === "setup";
      try {
        await post(
          "/vpn-client",
          { ...operation, system: state?.system },
          {
            timeout: setup ? 125000 : 15000,
          },
        );
        if (setup || operation.action === "save")
          setNotice({
            type: "success",
            message: t(setup ? "vpnClient.enabled" : "vpnClient.saved"),
          });
      } catch (error) {
        setNotice({
          type: "error",
          message: t(
            setup && isAxiosError(error) && error.response?.status === 409
              ? "vpnClient.conflict"
              : setup
                ? "vpnClient.systemError"
                : "vpnClient.failed",
          ),
        });
      }
      await refresh(
        operation.action === "setup" ? operation.settings?.profile : undefined,
      );
    });

  if (unavailable)
    return (
      <Alert
        type="warning"
        showIcon
        message={t("vpnClient.offline")}
        action={
          <Button onClick={() => setUnavailable(false)}>
            {t("vpnClient.retry")}
          </Button>
        }
      />
    );
  if (!state) return <Spin style={{ margin: 40 }} />;
  const profile = state.foreground
    ? undefined
    : state.profiles.find((p) => p.name === selected);
  const active = state.status;
  const needsService =
    !state.system &&
    state.error === "VPN service required" &&
    state.selection?.profile === selected;
  const service = (
    <ServiceCard
      state={state}
      busy={busy}
      selected={selected}
      needsService={needsService}
      submit={(copy) => {
        const settings = copy ? draft.current?.() : undefined;
        if (copy && !settings)
          return setNotice({ type: "error", message: t("vpnClient.badPorts") });
        return submit({
          action: "setup",
          settings: settings ?? undefined,
        });
      }}
      personal={() => submit({ action: "personal" })}
    />
  );
  const sessionControls = (
    <>
      <Button disabled={busy} onClick={() => submit({ action: "reconnect" })}>
        {t("vpnClient.reconnect")}
      </Button>
      <Button
        danger
        disabled={busy}
        onClick={() => submit({ action: "disconnect" })}
      >
        {t("vpnClient.disconnect")}
      </Button>
    </>
  );
  const connected = state.running && active?.state === "connected";
  const status = !state.running
    ? "vpnClient.disconnected"
    : connected
      ? "vpnClient.connected"
      : active?.state === "reconnecting"
        ? "vpnClient.reconnecting"
        : "vpnClient.connecting";
  return (
    <div
      style={{ width: "100%", maxWidth: 1240, margin: "0 auto" }}
      data-testid="vpn-client-page"
    >
      <Typography.Title level={4} style={{ marginTop: 0 }}>
        <SafetyCertificateOutlined /> {t("vpnClient.title")}
      </Typography.Title>
      <Typography.Paragraph type="secondary">
        {t(state.system ? "vpnClient.systemSubtitle" : "vpnClient.subtitle")}
      </Typography.Paragraph>
      {notice && (
        <Alert
          style={{ marginBottom: 16 }}
          showIcon
          closable
          afterClose={() => setNotice(undefined)}
          type={notice.type}
          message={notice.message}
        />
      )}
      {state.offline ? (
        service
      ) : (
        <Row gutter={[16, 16]}>
          <Col xs={24} lg={14}>
            <Space direction="vertical" size="middle" style={{ width: "100%" }}>
              <ProfileImport
                key={String(state.system)}
                system={state.system}
                busy={busy}
                running={state.running}
                run={run}
                refresh={refresh}
                setNotice={setNotice}
              />
              <Card size="small" title={t("vpnClient.profiles")}>
                {state.foreground ? (
                  <Space direction="vertical">
                    <Typography.Text>
                      {t("vpnClient.foreground")}
                    </Typography.Text>
                    <Space wrap>{sessionControls}</Space>
                  </Space>
                ) : !profile ? (
                  <Empty
                    image={Empty.PRESENTED_IMAGE_SIMPLE}
                    description={t("vpnClient.empty")}
                  />
                ) : (
                  <>
                    <Select
                      data-testid="vpn-profile"
                      aria-label={t("vpnClient.profileLabel")}
                      style={{ width: "100%", marginBottom: 16 }}
                      value={selected}
                      disabled={busy || state.running}
                      onChange={setSelected}
                      options={state.profiles.map((p) => ({
                        value: p.name,
                        label: p.name + " · " + (p.protocol || "WireGuard"),
                      }))}
                    />
                    {!state.running ? (
                      <Settings
                        key={JSON.stringify([
                          state.system,
                          profile.name,
                          profile.settings,
                        ])}
                        system={state.system}
                        needsService={needsService}
                        draft={draft}
                        profile={profile}
                        disabled={busy}
                        submit={submit}
                      />
                    ) : (
                      <Space wrap>
                        {sessionControls}
                        {state.profiles
                          .filter((p) => p.name !== selected)
                          .map((p) => (
                            <Popconfirm
                              key={p.name}
                              title={t("vpnClient.switchAsk", { name: p.name })}
                              onConfirm={() =>
                                submit({ action: "switch", name: p.name })
                              }
                            >
                              <Button disabled={busy}>
                                {t("vpnClient.switch")} · {p.name}
                              </Button>
                            </Popconfirm>
                          ))}
                      </Space>
                    )}
                  </>
                )}
              </Card>
              {active?.policy && (
                <LiveRules data={active.policy} busy={busy} submit={submit} />
              )}
            </Space>
          </Col>
          <Col xs={24} lg={10}>
            <Space direction="vertical" size="middle" style={{ width: "100%" }}>
              <Card
                size="small"
                title={t("vpnClient.status")}
                extra={
                  <Badge
                    status={
                      connected
                        ? "success"
                        : state.running
                          ? "processing"
                          : "default"
                    }
                    text={t(status)}
                  />
                }
              >
                <Descriptions column={1} size="small">
                  <Descriptions.Item label={t("vpnClient.protocol")}>
                    {profile?.protocol ||
                      (profile?.private ? "WireGuard" : "—")}
                  </Descriptions.Item>
                  <Descriptions.Item label={t("vpnClient.adapter")}>
                    {active?.interface || "—"}
                  </Descriptions.Item>
                  <Descriptions.Item label={t("vpnClient.address")}>
                    {active?.ip || "—"}
                  </Descriptions.Item>
                  {active?.profile_sync && (
                    <Descriptions.Item label={t("vpnClient.sync")}>
                      {t(
                        `vpnClient.sync_${active.profile_sync.phase}` as Parameters<
                          typeof t
                        >[0],
                      )}{" "}
                      · {active.profile_sync.active} /{" "}
                      {active.profile_sync.target ?? "—"}
                    </Descriptions.Item>
                  )}
                  {active && (
                    <Descriptions.Item label={t("vpnClient.handshake")}>
                      {active.handshake_age_seconds == null
                        ? "—"
                        : t("vpnClient.seconds", {
                            count: String(active.handshake_age_seconds),
                          })}
                    </Descriptions.Item>
                  )}
                  {active && (
                    <Descriptions.Item label={t("vpnClient.dns")}>
                      {active.private_dns ? t("vpnClient.ready") : "—"}
                    </Descriptions.Item>
                  )}
                  {active && (
                    <Descriptions.Item label={t("vpnClient.traffic")}>
                      {[active.tx_bytes, active.rx_bytes]
                        .map((n) =>
                          n == null ? "—" : (n / 1024).toFixed(1) + " KiB",
                        )
                        .join(" / ")}
                    </Descriptions.Item>
                  )}
                  {active && (
                    <Descriptions.Item label={t("vpnClient.retries")}>
                      {active.reconnects ?? "—"}
                    </Descriptions.Item>
                  )}
                </Descriptions>
                {state.error && state.selection?.profile === selected && (
                  <Alert
                    type="error"
                    showIcon
                    data-testid="vpn-connection-error"
                    message={
                      needsService
                        ? t("vpnClient.permission")
                        : state.error ===
                            "Gateway preflight failed before route installation"
                          ? t("vpnClient.gatewayError")
                          : state.error
                    }
                    style={{ marginTop: 12 }}
                  />
                )}
              </Card>
              {service}
              {active && (
                <Card size="small" title={t("vpnClient.services")}>
                  {active.services?.length
                    ? active.services.map((x) => (
                        <div key={JSON.stringify(x)}>
                          {x.kind} · {x.ip}:{x.port}
                        </div>
                      ))
                    : t("vpnClient.none")}
                  {!!active.peers?.length && (
                    <Typography.Paragraph>
                      {t("vpnClient.peers")} · {active.peers.join(" · ")}
                    </Typography.Paragraph>
                  )}
                </Card>
              )}
            </Space>
          </Col>
          {(active?.diagnostics || active?.policy) && (
            <Col xs={24}>
              <PerformanceCenter
                diagnostics={active?.diagnostics}
                policy={active?.policy}
                busy={busy}
                submit={submit}
              />
            </Col>
          )}
        </Row>
      )}
    </div>
  );
}
