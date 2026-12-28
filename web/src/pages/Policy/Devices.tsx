import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router-dom";
import {
  Alert,
  App,
  Badge,
  Button,
  Flex,
  Form,
  Input,
  Modal,
  Popconfirm,
  QRCode,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Typography,
} from "antd";
import {
  DownloadOutlined,
  PlusOutlined,
  QrcodeOutlined,
  ReloadOutlined,
} from "@ant-design/icons";
import {
  devices,
  changeDevice,
  exportDevice,
  exportMixedDevice,
  profileFile,
  suggestedDeviceHosts,
  type Accounts,
  type Device,
  type Profile,
} from "../../api/policy";
import { getApiErrorPayload } from "../../api/client";
import PrivateServices from "./PrivateServices";
import QuickDevice from "./QuickDevice";
import { useI18n } from "../../i18n";

import { protocols, transport } from "../../api/listeners";
function bytes(n: number) {
  const exp = Math.min(4, Math.floor(Math.log2(Math.max(1, n)) / 10));
  return (
    (n / 1024 ** exp).toFixed(exp ? 1 : 0) +
    " " +
    ["B", "KiB", "MiB", "GiB", "TiB"][exp]
  );
}
function download(profile: Profile, row: Device, format: "json" | "bpf") {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(profileFile(profile, format));
  a.download =
    "Bifrost-" +
    row.name.replace(/[^\p{L}\p{N}_.-]/gu, "_") +
    "-" +
    row.protocol +
    "-" +
    row.id.slice(0, 8) +
    "." +
    format;
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
function ImportProfile({
  row,
  host,
  localIps,
  revision,
  privateDevices,
  manual = false,
}: {
  row: Device;
  host: string;
  localIps: string[];
  revision: number;
  privateDevices: Device[];
  manual?: boolean;
}) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const candidates = useMemo(
    () => suggestedDeviceHosts(host, localIps),
    [host, localIps],
  );
  const [initialAutoServer] = useState(() => candidates[0] ?? "");
  const [server, setServer] = useState(initialAutoServer);
  const [privateId, setPrivateId] = useState<string>();
  const [profile, setProfile] = useState<Profile>();
  const [loading, setLoading] = useState(false);
  const [frame, setFrame] = useState(0);
  const [paused, setPaused] = useState(false);
  const [error, setError] = useState("");
  const exportSeq = useRef(0);
  useEffect(() => {
    if (!profile || paused) return;
    const timer = setInterval(
      () => setFrame((i) => (i + 1) % profile.frames.length),
      350,
    );
    return () => clearInterval(timer);
  }, [profile, paused]);
  const generate = useCallback(
    async (targetServer: string) => {
      const trimmed = targetServer.trim();
      if (!trimmed) return;
      const requestId = ++exportSeq.current;
      setLoading(true);
      setError("");
      setProfile(undefined);
      try {
        const nextProfile = await (privateId
          ? exportMixedDevice(revision, row.id, privateId, trimmed)
          : exportDevice(revision, row, trimmed));
        if (exportSeq.current !== requestId) return;
        setProfile(nextProfile);
        setFrame(0);
        setPaused(false);
      } catch (err) {
        if (exportSeq.current !== requestId) return;
        setProfile(undefined);
        setError(getApiErrorPayload(err).message);
      } finally {
        if (exportSeq.current === requestId) {
          setLoading(false);
        }
      }
    },
    [revision, row, privateId],
  );
  useEffect(() => {
    if (manual || !initialAutoServer) return;
    let cancelled = false;
    const requestId = ++exportSeq.current;
    setLoading(true);
    setError("");
    setProfile(undefined);
    void exportDevice(revision, row, initialAutoServer)
      .then((nextProfile) => {
        if (cancelled || exportSeq.current !== requestId) return;
        setProfile(nextProfile);
        setFrame(0);
        setPaused(false);
      })
      .catch((err) => {
        if (cancelled || exportSeq.current !== requestId) return;
        setProfile(undefined);
        setError(getApiErrorPayload(err).message);
      })
      .finally(() => {
        if (!cancelled && exportSeq.current === requestId) {
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [initialAutoServer, revision, row, manual]);
  return (
    <Flex vertical gap={14}>
      <Alert
        type="warning"
        showIcon
        title={l(
          "Anyone with this QR code or file can use this account. Share privately, one account per device.",
          "二维码和文件均包含登录凭据。请私下发送，每台设备使用独立账号。",
        )}
      />
      {row.protocol === "wireguard" && (
        <Typography.Text type="secondary">
          {l(
            "Only rule downloads use TUIC. Traffic uses WireGuard.",
            "仅规则更新使用 TUIC，代理流量使用 WireGuard。",
          )}
        </Typography.Text>
      )}
      {!row.pair &&
        row.managed &&
        row.protocol !== "wireguard" &&
        privateDevices.length > 0 && (
          <Flex vertical gap={6}>
            <Typography.Text strong>
              {l("Private network (optional)", "私有网络（可选）")}
            </Typography.Text>
            <Select
              aria-label={l("Private network account", "私有网络账号")}
              allowClear
              value={privateId}
              placeholder={
                row.private_device_id
                  ? l("Use server-side private identity", "使用服务端私网身份")
                  : l("Internet proxy only", "仅互联网代理")
              }
              options={privateDevices.map((device) => ({
                value: device.id,
                label: `${device.name} · ${device.private_ip ?? device.id.slice(0, 8)}`,
              }))}
              onChange={(value) => {
                exportSeq.current++;
                setPrivateId(value);
                setProfile(undefined);
                setError("");
                setLoading(false);
              }}
            />
            <Typography.Text type="secondary">
              {l(
                "Select only the WireGuard credentials assigned to this same device. Generate again to export both credentials; the private path does not replace the internet exit.",
                "仅选择分配给同一台设备的 WireGuard 账号。重新生成后配置包含两套凭据，私网不会替换互联网出口。",
              )}
            </Typography.Text>
          </Flex>
        )}
      <Space.Compact block>
        <Input
          aria-label={l("Server address", "服务器地址")}
          value={server}
          placeholder={l(
            "LAN/public IP or hostname",
            "局域网 / 公网 IP 或域名",
          )}
          onChange={(event) => {
            exportSeq.current++;
            setLoading(false);
            setError("");
            setServer(event.target.value);
            setProfile(undefined);
          }}
          onPressEnter={() => void generate(server)}
        />
        <Button
          type="primary"
          loading={loading}
          disabled={!server.trim()}
          onClick={() => void generate(server)}
        >
          {l("Generate profile", "生成配置")}
        </Button>
      </Space.Compact>
      {candidates.length > 0 ? (
        <Flex vertical gap={6} data-testid="device-export-host-options">
          <Flex wrap gap={6} align="center">
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {l("Detected addresses:", "可选地址：")}
            </Typography.Text>
            {candidates.map((candidate) => (
              <Button
                key={candidate}
                size="small"
                type={server.trim() === candidate ? "primary" : "default"}
                data-testid={`device-export-host-option-${candidate}`}
                onClick={() => {
                  setServer(candidate);
                  void generate(candidate);
                }}
              >
                {candidate}
              </Button>
            ))}
          </Flex>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {manual && !profile
              ? l(
                  "Device created. Confirm the gateway and generate the profile again.",
                  "设备已创建，确认网关地址后可重新生成配置。",
                )
              : l(
                  "Auto-selected for instant QR scanning. Pick another local IP or enter a public IP / DNS domain for remote access.",
                  "已自动选中默认地址并生成二维码；如需切换网卡或公网访问，可点选上方地址或手动输入。",
                )}
          </Typography.Text>
        </Flex>
      ) : (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {l(
            "Enter a reachable LAN/public IP or DNS domain to generate the sing-box profile.",
            "请输入手机可访问的局域网 / 公网 IP 或域名以生成 sing-box 配置。",
          )}
        </Typography.Text>
      )}
      {error && <Alert type="error" title={error} />}
      {loading && !profile && (
        <Typography.Text type="secondary">
          {l("Generating QR code...", "正在生成二维码...")}
        </Typography.Text>
      )}
      {profile && (
        <Flex vertical align="center" gap={10}>
          <Typography.Text>
            {l(
              "Open the scanner in sing-box and keep it pointed here.",
              "在 sing-box 内打开扫码，保持对准直到导入完成。",
            )}
          </Typography.Text>
          <QRCode
            type="svg"
            size={300}
            color="#000000"
            bgColor="#ffffff"
            errorLevel="M"
            value={profile.frames[frame]}
          />
          <Space>
            <Button type="text" size="small" onClick={() => setPaused(!paused)}>
              {paused ? l("Resume", "继续") : l("Pause", "暂停")}
            </Button>
            <Typography.Text type="secondary">
              {frame + 1} / {profile.frames.length}
            </Typography.Text>
            <Button
              type="text"
              size="small"
              onClick={() => {
                setPaused(true);
                setFrame((frame + 1) % profile.frames.length);
              }}
            >
              {l("Next", "下一帧")}
            </Button>
          </Space>
          <Space wrap>
            {(["bpf", "json"] as const).map((format) => (
              <Button
                key={format}
                icon={<DownloadOutlined />}
                type={format === "bpf" ? "primary" : "default"}
                onClick={() => download(profile, row, format)}
              >
                {l("Download", "下载") + " ." + format}
              </Button>
            ))}
          </Space>
          <Typography.Text type="secondary">
            {l(
              "Use .bpf for Apple sing-box or .json for a local configuration. Rules refresh over the tunnel every 15 minutes.",
              "苹果 sing-box 可打开 .bpf，也可导入 .json 本地配置。每 15 分钟通过隧道更新规则。",
            )}
          </Typography.Text>
        </Flex>
      )}
    </Flex>
  );
}

export default function Devices({ nodes }: { nodes: string[] }) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const { message } = App.useApp();
  const [data, setData] = useState<Accounts>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [edit, setEdit] = useState<{ row?: Device; revision: number }>();
  const [quick, setQuick] = useState<{ revision: number; host: string }>();
  const [share, setShare] = useState<{
    row: Device;
    revision: number;
    host?: string;
  }>();
  const [binding, setBinding] = useState<{ row: Device; revision: number }>();
  const [bindingId, setBindingId] = useState<string>();
  const seq = useRef(0);
  const [form] = Form.useForm();
  const protocol = Form.useWatch("protocol", form);
  const paired = Form.useWatch("paired", form);
  const system = Form.useWatch("system_interface", form);
  const visibleRows = data?.rows.filter((row) => !row.owner_id);
  async function refresh() {
    const request = ++seq.current;
    try {
      const next = await devices();
      if (seq.current === request) {
        setData(next);
        setError("");
      }
    } catch (e) {
      if (seq.current === request) setError(getApiErrorPayload(e).message);
    }
  }
  useEffect(() => {
    if (busy) return;
    if (!error) {
      void refresh();
    }
    const t = setInterval(() => {
      if (!document.hidden) void refresh();
    }, 5000);
    return () => {
      clearInterval(t);
    };
  }, [busy, error]);
  const listeners = data?.listeners ?? [];
  const privateEnabled = listeners.some(
    (listener) => listener.protocol === "wireguard" && listener.private_network,
  );
  const privateMembers = privateEnabled
    ? (data?.rows ?? []).filter(
        (row) =>
          !row.owner_id &&
          row.managed &&
          row.protocol === "wireguard" &&
          row.enabled &&
          (row.private_endpoint_available ?? row.available) &&
          !row.export_blocked,
      )
    : [];
  const options = listeners
    .filter((x) => x.supported)
    .map((x) => ({
      value: x.protocol,
      label: protocols[x.protocol] + " · " + x.port,
    }));
  const gateway =
    data?.private_enabled &&
    listeners.some(
      (x) => x.protocol === "wireguard" && x.private_network && x.supported,
    )
      ? listeners.find((x) => x.protocol === "hysteria2" && x.supported)
      : undefined;
  const exits = [
    { value: "auto", label: l("Policy rules", "按策略分流") },
    { value: "direct", label: l("Server direct", "服务器直出") },
    ...nodes.map((value) => ({ value, label: value })),
  ];
  async function mutate(
    change: Record<string, unknown>,
    revision = data!.revision,
    downloadHost?: string,
  ) {
    seq.current++;
    setBusy(true);
    try {
      const next = await changeDevice(revision, change);
      setData(next);
      const created = next.rows.find((r) => r.id === next.created_id && r.pair);
      if (downloadHost) {
        setQuick(undefined);
        if (!created) {
          message.warning(
            l(
              "Check the device list before trying again. No paired profile was returned.",
              "未返回配对配置，请先检查设备列表，避免重复创建。",
            ),
          );
          return;
        }
        try {
          const profile = await exportDevice(
            next.revision,
            created,
            downloadHost,
          );
          download(profile, created, "bpf");
          message.success(
            l(
              "Device created. Download again from QR & files if needed.",
              "设备已创建，可使用「扫码 / 下载」再次导出。",
            ),
          );
        } catch {
          message.warning(
            l(
              "Device created. Retry export from QR & files.",
              "设备已创建，可使用「扫码 / 下载」重试导出。",
            ),
          );
          setShare({
            row: created,
            revision: next.revision,
            host: downloadHost,
          });
        }
        return;
      }
      if (created) setShare({ row: created, revision: next.revision });
      setEdit(undefined);
      setBinding(undefined);
      message.success(l("Account updated", "账号已更新"));
    } catch (e) {
      message.error(getApiErrorPayload(e).message);
      setQuick(undefined);
      void refresh();
    } finally {
      setBusy(false);
    }
  }
  function open(row?: Device) {
    form.setFieldsValue({
      name: row?.name ?? "",
      paired: !!row?.pair,
      ip: row?.private_ip ?? "",
      system_interface: !!row?.pair?.network.system_interface,
      via_proxy: row?.pair?.network.via_proxy ?? false,
      tcp: row?.pair?.network.tcp.join(", ") ?? "",
      udp: row?.pair?.network.udp.join(", ") ?? "",
      protocol: row?.protocol ?? options[0]?.value,
      target: row?.target ?? "auto",
    });
    setEdit({ row, revision: data!.revision });
  }
  function startupHint(row: Device) {
    if (!row.enabled) return l("Disabled by policy", "策略已停用");
    if (row.export_blocked === "missing_credentials")
      return l("Client credentials unavailable", "缺少客户端凭据");
    if (row.export_blocked === "requires_auto") {
      return row.id
        ? l("Publish an auto binding first", "请先在策略绑定中发布 auto 绑定")
        : l("Create a named account to import", "匿名入口，请新建独立账号");
    }
    return l("Startup · read only", "启动配置 · 只读");
  }
  const canPair =
    privateEnabled &&
    !!data?.private_enabled &&
    protocol !== "wireguard" &&
    !edit?.row?.private_device_id;
  const ports = (text?: string) =>
    text?.trim() ? text.split(",").map(Number) : [];
  const needsTUIC =
    listeners.some((x) => x.protocol === "wireguard") &&
    !listeners.some((x) => x.protocol === "tuic");
  const current =
    share &&
    share.revision === data?.revision &&
    !error &&
    data.rows.some(
      (r) =>
        r.id === share.row.id &&
        r.managed === share.row.managed &&
        r.protocol === share.row.protocol &&
        r.enabled &&
        r.available &&
        !r.export_blocked,
    )
      ? share
      : undefined;
  const source =
    current && listeners.find((x) => x.protocol === current.row.protocol);
  return (
    <Flex vertical gap={14}>
      {data?.private_ha_mode && (
        <Alert
          type="info"
          showIcon
          title={l(
            "HA mode: use a WireGuard private endpoint or a mixed profile; proxy-only private bridging is disabled.",
            "高可用模式：使用 WireGuard 私网端点或混合配置；仅代理协议的私网桥接已禁用。",
          )}
        />
      )}
      <Flex justify="space-between" align="center" wrap gap={12}>
        <div>
          <Typography.Title level={5} style={{ margin: "0 0 3px" }}>
            {l("Device accounts", "设备账号")} · {visibleRows?.length ?? 0}
          </Typography.Title>
          <Typography.Text type="secondary">
            {l(
              "Changes take effect immediately. Traffic totals restart with the service.",
              "账号操作立即生效，无需发布策略。流量从服务启动时累计。",
            )}
          </Typography.Text>
        </div>
        <Space wrap>
          {data?.auto_services && !data.private_ha_mode && (
            <PrivateServices
              data={data}
              refresh={refresh}
              disabled={busy || !!error}
            />
          )}
          <Button icon={<ReloadOutlined />} disabled={busy} onClick={refresh}>
            {l("Refresh", "刷新")}
          </Button>
          {gateway && data && (
            <Button
              type="primary"
              icon={<PlusOutlined />}
              disabled={busy || !!error}
              onClick={() =>
                setQuick({ revision: data.revision, host: gateway.host })
              }
            >
              {l("New device", "新建设备")}
            </Button>
          )}
          <Button
            type={gateway ? "default" : "primary"}
            icon={<PlusOutlined />}
            disabled={!options.length || busy || !!error}
            onClick={() => open()}
          >
            {l("New account", "新建账号")}
          </Button>
        </Space>
      </Flex>
      {error ? (
        <Alert showIcon type="error" title={error} />
      ) : data && !options.length ? (
        <Alert
          showIcon
          type="info"
          title={l(
            "Enable a VPN listener to create accounts. Shadowsocks requires multi-user AES 2022.",
            "启用 VPN 监听后即可新建账号。Shadowsocks 需要多用户 AES 2022。",
          )}
          action={
            <Link to="/settings?tab=proxy">
              <Button size="small" type="link">
                {l("Configure listeners", "前往协议监听开启")}
              </Button>
            </Link>
          }
        />
      ) : null}
      {needsTUIC && (
        <Alert
          type="info"
          title={l(
            "WireGuard profiles require an active TUIC listener to fetch rules.",
            "WireGuard 配置需要已启用的 TUIC 监听来下载规则。",
          )}
        />
      )}
      <Table<Device>
        size="middle"
        loading={!data && !error}
        rowKey={(r) => [r.managed, r.protocol, r.id].join("/")}
        dataSource={visibleRows}
        scroll={{ x: 990 }}
        pagination={{ hideOnSinglePage: true, pageSize: 12 }}
        columns={[
          {
            title: l("Device / account", "设备 / 账号"),
            width: 220,
            render: (_, r) => (
              <Flex vertical align="start" gap={4}>
                <Typography.Text
                  strong
                  style={{ maxWidth: 205 }}
                  ellipsis={{ tooltip: true }}
                >
                  {r.name || l("Startup account", "启动账号")}
                </Typography.Text>
                {r.pair && (
                  <Tag color="cyan">
                    WireGuard ·{" "}
                    {r.pair.network.via_proxy
                      ? l("via proxy", "经代理")
                      : l("direct", "直连")}
                  </Tag>
                )}
                {r.private_device_id && (
                  <Tag color="blue">
                    {l("Private identity", "私网身份")}:{" "}
                    {data?.rows.find(
                      (device) =>
                        device.managed &&
                        device.protocol === "wireguard" &&
                        device.id === r.private_device_id,
                    )?.name || r.private_device_id.slice(0, 8)}
                  </Tag>
                )}
                {r.id && (
                  <Typography.Text
                    style={{ fontSize: 12, maxWidth: 195 }}
                    type="secondary"
                    copyable
                    ellipsis={{ tooltip: true }}
                  >
                    {r.id}
                  </Typography.Text>
                )}
              </Flex>
            ),
          },
          {
            title: l("Protocol", "协议"),
            width: 138,
            render: (_, r) => {
              const source = listeners.find((x) => x.protocol === r.protocol);
              return (
                <Flex vertical align="start" gap={4}>
                  <Tag>{protocols[r.protocol]}</Tag>
                  {source && (
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {transport[r.protocol]} · {source.port}
                    </Typography.Text>
                  )}
                </Flex>
              );
            },
          },
          {
            title: l("Exit", "出口"),
            render: (_, r) =>
              exits.find((x) => x.value === r.target)?.label ??
              (r.target === "inherit" ? l("Inherit", "继承规则") : r.target),
          },
          {
            title: l("Status / last IP", "状态 / 最近 IP"),
            width: 165,
            render: (_, r) => (
              <Flex vertical>
                <Badge
                  status={
                    r.enabled &&
                    (r.available || r.private_endpoint_available) &&
                    r.online
                      ? "success"
                      : "default"
                  }
                  text={
                    !r.enabled
                      ? l("Disabled", "已停用")
                      : !r.available && !r.private_endpoint_available
                        ? l("Unavailable", "未监听")
                        : r.online
                          ? l("Online", "在线")
                          : l("Offline", "离线")
                  }
                />
                <Typography.Text
                  type="secondary"
                  style={{ overflowWrap: "anywhere" }}
                  title={r.last ? new Date(r.last * 1000).toLocaleString() : ""}
                >
                  {r.ip || "—"}
                </Typography.Text>
                {r.pair?.network.system_interface && (
                  <Tag>{l("OS interface", "系统网卡")}</Tag>
                )}
                {r.private_ip && (
                  <Typography.Text copyable type="secondary">
                    {l("Private IP", "私网 IP")}: {r.private_ip}
                  </Typography.Text>
                )}
                {r.wireguard_status && (
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {r.pair &&
                      (r.wireguard_status.online
                        ? l("Private online · ", "私网在线 · ")
                        : l("Private offline · ", "私网离线 · "))}
                    {l("Handshake RTT", "握手延迟")}:{" "}
                    {r.wireguard_status.handshake_rtt_ms == null
                      ? l("Unknown", "未知")
                      : `${r.wireguard_status.handshake_rtt_ms} ms`}
                    {" · "}
                    {l("Reconnects", "重连")}: {r.wireguard_status.reconnects}
                  </Typography.Text>
                )}
              </Flex>
            ),
          },
          {
            title: l("Upload / download", "上传 / 下载"),
            width: 155,
            render: (_, r) => (
              <Flex vertical>
                <span>↑ {bytes(r.up)}</span>
                <span>↓ {bytes(r.down)}</span>
              </Flex>
            ),
          },
          {
            title: l("Actions", "操作"),
            width: 210,
            render: (_, r) => (
              <Space size={3} wrap>
                <Button
                  size="small"
                  type="link"
                  disabled={
                    !!r.export_blocked ||
                    !r.enabled ||
                    !r.available ||
                    busy ||
                    !!error
                  }
                  title={
                    r.export_blocked === "conflict"
                      ? l("Duplicate account ID", "账号 ID 冲突")
                      : r.export_blocked === "private_only_export"
                        ? l(
                            "Private-only static WireGuard credential; use private-only export",
                            "仅私网静态 WireGuard 凭据，请使用仅私网导出",
                          )
                        : r.private_endpoint_available && !r.available
                          ? l(
                              "Use a mixed profile from a proxy account",
                              "请从代理账号导出混合配置",
                            )
                          : undefined
                  }
                  icon={<QrcodeOutlined />}
                  onClick={() => setShare({ row: r, revision: data!.revision })}
                >
                  {l("QR & files", "扫码 / 下载")}
                </Button>
                {r.export_blocked === "conflict" && (
                  <Typography.Text type="warning">
                    {l("Duplicate account ID", "账号 ID 冲突")}
                  </Typography.Text>
                )}
                {!r.managed ? (
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {startupHint(r)}
                  </Typography.Text>
                ) : (
                  <>
                    <Button
                      size="small"
                      type="link"
                      disabled={busy}
                      onClick={() => open(r)}
                    >
                      {l("Edit", "编辑")}
                    </Button>
                    {!r.pair &&
                      r.protocol !== "wireguard" &&
                      (privateEnabled || r.private_device_id) && (
                        <Button
                          type="link"
                          size="small"
                          disabled={
                            busy ||
                            !!error ||
                            (!!data?.private_ha_mode && !r.private_device_id)
                          }
                          onClick={() => {
                            setBindingId(r.private_device_id ?? undefined);
                            setBinding({ row: r, revision: data!.revision });
                          }}
                        >
                          {l("Private identity", "私网身份")}
                        </Button>
                      )}
                    {(["enable", "rotate", "delete"] as const).map((action) => {
                      const label =
                        action === "enable"
                          ? r.enabled
                            ? l("Disable", "停用")
                            : l("Enable", "启用")
                          : action === "rotate"
                            ? l("Reset", "重置")
                            : l("Delete", "删除");
                      return (
                        <Popconfirm
                          key={action}
                          title={label + " · " + r.name + "?"}
                          description={
                            action === "rotate"
                              ? l(
                                  "Old files will stop working.",
                                  "旧配置立即失效，请重新导入。",
                                )
                              : undefined
                          }
                          onConfirm={() =>
                            mutate({
                              action,
                              id: r.id,
                              ...(action === "enable"
                                ? { enabled: !r.enabled }
                                : {}),
                            })
                          }
                        >
                          <Button
                            size="small"
                            type="link"
                            danger={action === "delete"}
                            disabled={
                              busy ||
                              (action === "rotate" &&
                                !r.available &&
                                !r.private_endpoint_available)
                            }
                          >
                            {label}
                          </Button>
                        </Popconfirm>
                      );
                    })}
                  </>
                )}
              </Space>
            ),
          },
        ]}
      />
      {quick && (
        <QuickDevice
          host={quick.host}
          busy={busy}
          onCancel={() => setQuick(undefined)}
          onCreate={(name, host) =>
            void mutate(
              {
                action: "create",
                name,
                protocol: "hysteria2",
                target: "auto",
                network: { via_proxy: true, tcp: [], udp: [] },
              },
              quick.revision,
              host,
            )
          }
        />
      )}
      <Modal
        title={
          edit?.row
            ? l("Edit account", "编辑账号")
            : l("New account", "新建账号")
        }
        open={!!edit}
        forceRender
        confirmLoading={busy}
        onCancel={() => setEdit(undefined)}
        onOk={() => form.submit()}
      >
        <Form
          form={form}
          layout="vertical"
          onFinish={(values) => {
            if (!edit) return;
            const network =
              canPair && values.paired
                ? {
                    ip: values.ip?.trim() || undefined,
                    via_proxy: !!values.via_proxy,
                    ...(system ? { system_interface: true } : {}),
                    tcp: ports(values.tcp),
                    udp: ports(values.udp),
                  }
                : undefined;
            void mutate(
              {
                ...(edit.row
                  ? { action: "edit", id: edit.row.id }
                  : { action: "create", protocol: values.protocol }),
                name: values.name,
                target: values.target,
                network,
              },
              edit.revision,
            );
          }}
        >
          <Form.Item
            name="name"
            label={l("Device name", "设备名称")}
            rules={[{ required: true, whitespace: true }]}
          >
            <Input placeholder="iPhone" maxLength={32} />
          </Form.Item>
          <Form.Item
            name="protocol"
            label={l("Protocol", "协议")}
            rules={[{ required: true }]}
          >
            <Select disabled={!!edit?.row} options={options} />
          </Form.Item>
          <Form.Item
            name="target"
            label={l("Server exit", "服务器出口")}
            rules={[{ required: true }]}
          >
            <Select disabled={!!edit?.row?.private_only} options={exits} />
          </Form.Item>
          {protocol !== "wireguard" &&
            privateEnabled &&
            !data?.private_enabled && (
              <Alert
                type="info"
                showIcon
                title={l(
                  "Enable Private Network to add a WireGuard identity.",
                  "请先在私网管理中启用私网，再为设备分配 WireGuard 身份。",
                )}
              />
            )}
          {canPair && (
            <Form.Item
              name="paired"
              valuePropName="checked"
              label={l(
                "Include a private WireGuard identity",
                "同时分配 WireGuard 私网身份",
              )}
            >
              <Switch
                disabled={!!edit?.row?.pair}
                data-testid="device-private"
              />
            </Form.Item>
          )}
          {canPair && paired && (
            <>
              <Form.Item name="ip" label={l("Private IP", "私网 IP")}>
                <Input
                  disabled={!!edit?.row?.pair}
                  placeholder={l(
                    "Automatic · 10.77.0.2–254",
                    "自动分配 · 10.77.0.2–254",
                  )}
                />
              </Form.Item>
              <Form.Item
                name="via_proxy"
                valuePropName="checked"
                label={l(
                  "Reach gateway loopback through the proxy",
                  "经代理连接网关回环地址",
                )}
              >
                <Switch />
              </Form.Item>
              <Form.Item
                name="system_interface"
                valuePropName="checked"
                label={l(
                  "System WireGuard interface (advanced)",
                  "WireGuard 系统网卡（高级）",
                )}
                rules={[
                  {
                    validator: async (_, on) => {
                      if (
                        on &&
                        [
                          form.getFieldValue("tcp"),
                          form.getFieldValue("udp"),
                        ].some((v) => v?.trim())
                      )
                        throw new Error(
                          l(
                            "Clear loopback ports first",
                            "请先清空回环转发端口",
                          ),
                        );
                    },
                  },
                ]}
              >
                <Switch />
              </Form.Item>
              {system && (
                <Alert
                  type="warning"
                  showIcon
                  title={l(
                    "Requires privileged standalone sing-box. Use the host firewall for inbound access. Loopback forwarding and app-based VPN clients are not supported in this mode.",
                    "需要有系统权限的独立 sing-box。入站访问由主机防火墙控制，此模式不使用回环转发，不适用于手机或 SFM。",
                  )}
                />
              )}
              <Flex gap={12}>
                {["tcp", "udp"].map((key) => (
                  <Form.Item
                    key={key}
                    name={key}
                    style={{ flex: 1 }}
                    label={
                      l("Local service ports", "本机服务端口") +
                      " · " +
                      key.toUpperCase()
                    }
                    rules={[
                      {
                        validator: async (_, value) => {
                          const list = ports(value);
                          if (
                            (value?.trim() &&
                              !/^\s*\d+\s*(,\s*\d+\s*)*$/.test(value)) ||
                            list.some(
                              (port) =>
                                !Number.isInteger(port) ||
                                port < 1 ||
                                port > 65535,
                            ) ||
                            list.length !== new Set(list).size
                          ) {
                            throw new Error(
                              l(
                                "Enter unique ports from 1 to 65535",
                                "请输入不重复的 1 到 65535 端口号",
                              ),
                            );
                          }
                        },
                      },
                    ]}
                  >
                    <Input
                      placeholder={key === "tcp" ? "7455, 8080" : "5353"}
                    />
                  </Form.Item>
                ))}
              </Flex>
              {!system && (
                <Alert
                  showIcon
                  type="info"
                  title={l(
                    "Leave ports blank for a client-only device. Grant access separately in Private Network. Reimport the profile after changing these ports.",
                    "只访问其他设备时，端口留空。在私网管理中另行授权。修改本机端口后需重新导入配置。",
                  )}
                />
              )}
            </>
          )}
          <Typography.Text type="secondary">
            {l(
              "Only active listeners are available. Your phone connects directly by default and uses this exit for matching sites.",
              "仅可选择已启用的监听。手机默认直连，命中代理清单后使用所选出口。",
            )}
          </Typography.Text>
        </Form>
      </Modal>
      <Modal
        title={l("Associate a private device", "关联私有设备身份")}
        open={!!binding}
        confirmLoading={busy}
        onCancel={() => setBinding(undefined)}
        onOk={() => {
          if (!binding) return;
          void mutate(
            bindingId
              ? {
                  action: "bind_private",
                  id: binding.row.id,
                  private_id: bindingId,
                }
              : { action: "unbind_private", id: binding.row.id },
            binding.revision,
          );
        }}
        okButtonProps={{
          disabled: bindingId === (binding?.row.private_device_id ?? undefined),
        }}
      >
        <Flex vertical gap={12}>
          <Alert
            showIcon
            type="info"
            title={l(
              "This links an authenticated proxy credential to a private device. It does not grant any port permission; the private network ACL and gateway still govern access. Changing it disconnects existing authenticated sessions.",
              "这会显式关联代理账号和私有设备身份，不会授予任何端口权限；实际访问由私网 ACL 和网关决定。变更会断开当前认证会话。",
            )}
          />
          <Select
            aria-label={l("Canonical private device", "私网设备")}
            allowClear
            value={bindingId}
            placeholder={l("Not associated", "未关联")}
            options={privateMembers.map((device) => ({
              disabled: !!data?.private_ha_mode,
              value: device.id,
              label: `${device.name} · ${device.private_ip ?? device.id.slice(0, 8)}`,
            }))}
            onChange={setBindingId}
          />
        </Flex>
      </Modal>
      <Modal
        title={
          "sing-box · " +
          (current?.row.name || (source && protocols[source.protocol]) || "")
        }
        footer={null}
        open={!!current}
        destroyOnHidden
        onCancel={() => setShare(undefined)}
      >
        {current && (
          <ImportProfile
            row={current.row}
            manual={!!current.host}
            host={current.host ?? source?.host ?? ""}
            localIps={data?.local_ips ?? []}
            revision={current.revision}
            privateDevices={privateMembers}
          />
        )}
      </Modal>
    </Flex>
  );
}
