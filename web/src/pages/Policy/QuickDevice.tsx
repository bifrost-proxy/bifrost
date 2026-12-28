import { Alert, Button, Form, Input, Modal, Typography } from "antd";
import { useI18n } from "../../i18n";

export function validGateway(host: string) {
  if (
    !host ||
    host.length > 253 ||
    /(^|\.)(local|invalid|localhost)$/i.test(host)
  )
    return false;
  if (host.includes(":")) {
    if (!/^[a-fA-F0-9:.]+$/.test(host)) return false;
    try {
      const ip = new URL("http://[" + host + "]/").hostname;
      return ip !== "[::]" && !/^\[ff[0-9a-f]{2}:/.test(ip);
    } catch {
      return false;
    }
  }
  if (/^[0-9.]+$/.test(host)) {
    const parts = host.split(".");
    return (
      parts.length === 4 &&
      parts.every(
        (part) => /^(0|[1-9]\d{0,2})$/.test(part) && Number(part) <= 255,
      ) &&
      host !== "0.0.0.0" &&
      (Number(parts[0]) < 224 || Number(parts[0]) > 239)
    );
  }
  return host
    .split(".")
    .every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(label));
}

export default function QuickDevice({
  host,
  busy,
  onCancel,
  onCreate,
}: {
  host: string;
  busy: boolean;
  onCancel: () => void;
  onCreate: (name: string, host: string) => void;
}) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  return (
    <Modal
      open
      title={l("New private device", "新建私网设备")}
      onCancel={() => {
        if (!busy) onCancel();
      }}
      destroyOnHidden
      footer={null}
    >
      <Form
        name="quick"
        layout="vertical"
        initialValues={{ host }}
        disabled={busy}
        onFinish={({ name, host }) => {
          if (busy) return;
          onCreate(name.trim(), host.trim());
        }}
      >
        <Typography.Paragraph>
          {l(
            "Automatic private IP via Hysteria 2 and WireGuard. Local services stay closed. Use New account for other transports or ports.",
            "通过 Hysteria 2 承载 WireGuard，自动分配私网 IP。默认不开放本机服务。其他协议或端口可在「新建账号」中设置。",
          )}
        </Typography.Paragraph>
        <Form.Item
          name="name"
          label={l("Device name", "设备名称")}
          rules={[{ required: true, whitespace: true }]}
        >
          <Input autoFocus maxLength={32} placeholder="iPad" />
        </Form.Item>
        <Form.Item
          name="host"
          label={l("Gateway address", "网关地址")}
          extra={l(
            "For cellular access, confirm the public IP or DNS name of the HY2 server. Omit the port.",
            "跨网使用请确认这里是 HY2 服务器的公网 IP 或域名，不含端口。",
          )}
          rules={[
            { required: true, whitespace: true },
            {
              validator: async (_, value: string) => {
                if (!value || validGateway(value.trim())) return;
                throw new Error();
              },
              message: l("Enter an IP or hostname only", "只填 IP 或域名"),
            },
          ]}
        >
          <Input />
        </Form.Item>
        <Alert
          showIcon
          type="warning"
          title={l(
            "This file contains private keys. Import it on one device only.",
            "文件包含私钥，请仅在一台设备上导入。",
          )}
        />
        <Button
          block
          style={{ marginTop: 16 }}
          loading={busy}
          type="primary"
          htmlType="submit"
        >
          {l("Create and download .bpf", "创建并下载 .bpf")}
        </Button>
      </Form>
    </Modal>
  );
}
