import { useEffect, useRef, useState } from "react";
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
  profileFile,
  type Accounts,
  type Device,
  type Profile,
} from "../../api/policy";
import { getApiErrorPayload } from "../../api/client";
import { useI18n } from "../../i18n";

const protocols: Record<string, string> = {
  tuic: "TUIC",
  hysteria2: "Hysteria 2",
  wireguard: "WireGuard",
  trojan: "Trojan",
  ss: "Shadowsocks",
};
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
  revision,
}: {
  row: Device;
  host: string;
  revision: number;
}) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const [server, setServer] = useState(host);
  const [profile, setProfile] = useState<Profile>();
  const [loading, setLoading] = useState(false);
  const [frame, setFrame] = useState(0);
  const [paused, setPaused] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!profile || paused) return;
    const timer = setInterval(
      () => setFrame((i) => (i + 1) % profile.frames.length),
      350,
    );
    return () => clearInterval(timer);
  }, [profile, paused]);
  async function generate() {
    setLoading(true);
    setError("");
    try {
      setProfile(await exportDevice(revision, row.id, server.trim()));
      setFrame(0);
    } catch (e) {
      setError(getApiErrorPayload(e).message);
    } finally {
      setLoading(false);
    }
  }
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
      <Space.Compact block>
        <Input
          aria-label={l("Server address", "服务器地址")}
          disabled={loading}
          value={server}
          placeholder={l("Public IP or hostname", "服务器公网 IP 或域名")}
          onChange={(e) => {
            setServer(e.target.value);
            setProfile(undefined);
          }}
        />
        <Button
          type="primary"
          loading={loading}
          disabled={!server.trim()}
          onClick={generate}
        >
          {l("Generate profile", "生成配置")}
        </Button>
      </Space.Compact>
      {error && <Alert type="error" title={error} />}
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
  const [share, setShare] = useState<{ row: Device; revision: number }>();
  const seq = useRef(0);
  const [form] = Form.useForm();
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
    if (busy || error) return;
    void refresh();
    const t = setInterval(() => {
      if (!document.hidden) void refresh();
    }, 5000);
    return () => {
      clearInterval(t);
    };
  }, [busy, error]);
  const listeners = data?.listeners ?? [];
  const options = listeners
    .filter((x) => x.supported)
    .map((x) => ({
      value: x.protocol,
      label: protocols[x.protocol] + " · " + x.port,
    }));
  const exits = [
    { value: "auto", label: l("Policy rules", "按策略分流") },
    { value: "direct", label: l("Server direct", "服务器直出") },
    ...nodes.map((value) => ({ value, label: value })),
  ];
  async function mutate(
    change: Record<string, unknown>,
    revision = data!.revision,
  ) {
    seq.current++;
    setBusy(true);
    try {
      setData(await changeDevice(revision, change));
      setEdit(undefined);
      message.success(l("Account updated", "账号已更新"));
    } catch (e) {
      message.error(getApiErrorPayload(e).message);
      void refresh();
    } finally {
      setBusy(false);
    }
  }
  function open(row?: Device) {
    form.setFieldsValue({
      name: row?.name ?? "",
      protocol: row?.protocol ?? options[0]?.value,
      target: row?.target ?? "auto",
    });
    setEdit({ row, revision: data!.revision });
  }
  const needsTUIC =
    listeners.some((x) => x.protocol === "wireguard") &&
    !listeners.some((x) => x.protocol === "tuic");
  const current =
    share && share.revision === data?.revision && !error ? share : undefined;
  const source =
    current && listeners.find((x) => x.protocol === current.row.protocol);
  return (
    <Flex vertical gap={14}>
      <Flex justify="space-between" align="center" wrap gap={12}>
        <div>
          <Typography.Title level={5} style={{ margin: "0 0 3px" }}>
            {l("Device accounts", "设备账号")} · {data?.rows.length ?? 0}
          </Typography.Title>
          <Typography.Text type="secondary">
            {l(
              "Changes take effect immediately. Traffic totals restart with the service.",
              "账号操作立即生效，无需发布策略。流量从服务启动时累计。",
            )}
          </Typography.Text>
        </div>
        <Space>
          <Button icon={<ReloadOutlined />} disabled={busy} onClick={refresh}>
            {l("Refresh", "刷新")}
          </Button>
          <Button
            type="primary"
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
        rowKey={(r) => r.protocol + "/" + r.id}
        dataSource={data?.rows}
        scroll={{ x: 1120 }}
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
            render: (_, r) => <Tag>{protocols[r.protocol]}</Tag>,
          },
          {
            title: l("Exit", "出口"),
            render: (_, r) =>
              exits.find((x) => x.value === r.target)?.label ??
              (r.target === "inherit" ? l("Inherit", "继承规则") : r.target),
          },
          {
            title: l("Status / last IP", "状态 / 最近 IP"),
            render: (_, r) => (
              <Flex vertical>
                <Badge
                  status={
                    r.enabled && r.available && r.online ? "success" : "default"
                  }
                  text={
                    !r.enabled
                      ? l("Disabled", "已停用")
                      : !r.available
                        ? l("Unavailable", "未监听")
                        : r.online
                          ? l("Online", "在线")
                          : l("Offline", "离线")
                  }
                />
                <Typography.Text
                  type="secondary"
                  title={r.last ? new Date(r.last * 1000).toLocaleString() : ""}
                >
                  {r.ip || "—"}
                </Typography.Text>
              </Flex>
            ),
          },
          {
            title: l("Upload / download", "上传 / 下载"),
            render: (_, r) => (
              <Flex vertical>
                <span>↑ {bytes(r.up)}</span>
                <span>↓ {bytes(r.down)}</span>
              </Flex>
            ),
          },
          {
            title: l("Actions", "操作"),
            width: 372,
            fixed: "end",
            render: (_, r) =>
              !r.managed ? (
                <Typography.Text type="secondary">
                  {l("Startup account · read only", "启动配置 · 只读")}
                </Typography.Text>
              ) : (
                <Space size={3} wrap>
                  <Button
                    size="small"
                    type="link"
                    disabled={!r.enabled || !r.available || busy || !!error}
                    icon={<QrcodeOutlined />}
                    onClick={() =>
                      setShare({ row: r, revision: data!.revision })
                    }
                  >
                    {l("QR & files", "扫码 / 下载")}
                  </Button>
                  <Button
                    size="small"
                    type="link"
                    disabled={busy}
                    onClick={() => open(r)}
                  >
                    {l("Edit", "编辑")}
                  </Button>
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
                            busy || (action === "rotate" && !r.available)
                          }
                        >
                          {label}
                        </Button>
                      </Popconfirm>
                    );
                  })}
                </Space>
              ),
          },
        ]}
      />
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
            if (edit)
              void mutate(
                edit.row
                  ? {
                      action: "edit",
                      id: edit.row.id,
                      name: values.name,
                      target: values.target,
                    }
                  : { action: "create", ...values },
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
            <Select options={exits} />
          </Form.Item>
          <Typography.Text type="secondary">
            {l(
              "Only active listeners are available. Your phone connects directly by default and uses this exit for matching sites.",
              "仅可选择已启用的监听。手机默认直连，命中代理清单后使用所选出口。",
            )}
          </Typography.Text>
        </Form>
      </Modal>
      <Modal
        title={"sing-box · " + (current?.row.name ?? "")}
        footer={null}
        open={!!current}
        destroyOnHidden
        onCancel={() => setShare(undefined)}
      >
        {current && (
          <ImportProfile
            row={current.row}
            host={source?.host ?? ""}
            revision={current.revision}
          />
        )}
      </Modal>
    </Flex>
  );
}
