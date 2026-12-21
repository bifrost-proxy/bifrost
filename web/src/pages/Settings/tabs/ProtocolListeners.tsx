import { useCallback, useEffect, useRef, useState } from "react";
import { ApiOutlined, ReloadOutlined } from "@ant-design/icons";
import {
  Alert,
  Badge,
  Button,
  Card,
  Flex,
  Space,
  Table,
  Typography,
} from "antd";
import { useI18n } from "../../../i18n";
import { loadListeners, protocols, transport } from "../../../api/listeners";
import QuicDiagnostics from "./QuicDiagnostics";

export default function ProtocolListeners({ mainPort }: { mainPort?: number }) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const [sockets, setSockets] =
    useState<Awaited<ReturnType<typeof loadListeners>>>();
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const seq = useRef(0);
  const refresh = useCallback(async (manual = false) => {
    const id = ++seq.current;
    if (manual) setBusy(true);
    try {
      const next = await loadListeners();
      if (id === seq.current) {
        setSockets(next);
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
  const rows = Object.keys(protocols).map((protocol) => ({
    protocol,
    socket: sockets?.find((s) => s.protocol === protocol),
  }));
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
              {sockets.length} / {rows.length}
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
        <Space wrap size={12}>
          {mainPort && (
            <Typography.Text>
              {l("Main proxy", "主代理")}{" "}
              <Typography.Text code>TCP {mainPort}</Typography.Text>
            </Typography.Text>
          )}
          <Typography.Text type="secondary">
            {l(
              "Listening on this server does not guarantee public access.",
              "监听状态仅表示服务端已绑定端口，公网可达性取决于网络和防火墙。",
            )}
          </Typography.Text>
        </Space>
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
        <Table
          size="small"
          pagination={false}
          dataSource={rows}
          rowKey="protocol"
          scroll={{ x: 740 }}
          loading={!sockets && !failed}
          columns={[
            {
              title: l("Protocol", "协议"),
              render: (_, r) => (
                <Typography.Text strong>
                  {protocols[r.protocol]}
                </Typography.Text>
              ),
            },
            {
              title: l("Status", "状态"),
              render: (_, r) => (
                <Badge
                  status={r.socket ? "success" : "default"}
                  text={
                    !sockets
                      ? l("Unknown", "未知")
                      : r.socket
                        ? l("Listening", "监听中")
                        : l("Inactive", "未监听")
                  }
                />
              ),
            },
            {
              title: l("Port", "端口"),
              render: (_, r) =>
                r.socket ? (
                  <Typography.Text code>{r.socket.port}</Typography.Text>
                ) : (
                  "—"
                ),
            },
            {
              title: l("Transport", "传输"),
              render: (_, r) => transport[r.protocol],
            },
            {
              title: l("Bind address", "监听地址"),
              render: (_, r) =>
                r.socket ? (
                  <Typography.Text style={{ overflowWrap: "anywhere" }}>
                    {r.socket.address}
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
      </Flex>
    </Card>
  );
}
