import { useEffect, useRef, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Descriptions,
  Flex,
  Modal,
  Typography,
} from "antd";
import { getApiErrorPayload } from "../../../api/client";
import { useI18n } from "../../../i18n";
import {
  checkSteps,
  diagnose,
  protocols,
  type CheckLayer,
  type CheckResults,
  type SocketInfo,
} from "../../../api/listeners";

export default function QuicDiagnostics({ socket }: { socket: SocketInfo }) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<CheckResults>();
  const [error, setError] = useState<"busy" | "unavailable">();
  const [checked, setChecked] = useState<Date>();
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);
  const run = async () => {
    request.current?.abort();
    const next = new AbortController();
    request.current = next;
    setOpen(true);
    setBusy(true);
    setResult(undefined);
    setError(undefined);
    setChecked(undefined);
    try {
      const layers = await diagnose(socket, next.signal);
      if (!next.signal.aborted) {
        setResult(layers);
        setChecked(new Date());
      }
    } catch (e) {
      if (!next.signal.aborted)
        setError(getApiErrorPayload(e).status === 429 ? "busy" : "unavailable");
    } finally {
      if (!next.signal.aborted) setBusy(false);
    }
  };
  const names = {
    client: l("Local client reachability", "本机客户端可达性"),
    quic_tls: l("QUIC / TLS handshake", "QUIC / TLS 握手"),
    auth: l("Authentication", "认证"),
    tcp: l("TCP echo", "TCP 回包"),
    udp: l("UDP echo", "UDP 回包"),
  };
  const evidence = (layer?: CheckLayer) => {
    switch (layer?.status) {
      case "passed":
        return (
          <Badge
            status="success"
            text={
              l("Passed", "通过") + " · " + (layer.elapsed_ms || "<1") + " ms"
            }
          />
        );
      case "failed":
        return <Badge status="error" text={l("Failed", "失败")} />;
      case "timeout":
        return (
          <Badge
            status="warning"
            text={l("No reply · cause unknown", "未收到响应，原因未知")}
          />
        );
      default:
        return <Badge status="default" text={l("Unknown", "未知")} />;
    }
  };
  const setting = "BIFROST_" + socket.protocol.toUpperCase() + "_PROBE_USER";
  const note = {
    no_loopback: l(
      "This listener does not bind to loopback.",
      "该监听器未绑定回环地址。",
    ),
    no_test_account: l(
      "Set " +
        setting +
        " to the ID of a dedicated, enabled test account to check authentication and relay.",
      "请将 " + setting + " 设为已启用的独立测试账号 ID，再检查认证和转发。",
    ),
    unavailable: l("The local check could not finish.", "本机诊断未能完成。"),
  };
  return (
    <>
      <Button size="small" onClick={() => void run()}>
        {l("Run check", "运行诊断")}
      </Button>
      <Modal
        destroyOnHidden
        open={open}
        title={
          protocols[socket.protocol] +
          " · " +
          l("Local diagnostics", "本机诊断") +
          " · " +
          socket.port
        }
        onCancel={() => {
          request.current?.abort();
          setOpen(false);
        }}
        footer={
          <Button type="primary" loading={busy} onClick={() => void run()}>
            {busy ? l("Checking", "正在检查") : l("Check again", "重新诊断")}
          </Button>
        }
      >
        <Flex
          vertical
          gap={12}
          aria-live="polite"
          data-testid="quic-diagnostics"
        >
          <Typography.Text>
            {l(
              "A client on this server checks the listener and local echo services. Reachability from other devices and internet access remain unknown.",
              "通过服务器本机客户端检查监听器和本地回包。其他设备的可达性及公网出口仍为未知。",
            )}
          </Typography.Text>
          <Descriptions size="small" column={1} bordered>
            <Descriptions.Item label={l("Server socket", "服务端口")}>
              {error === "unavailable" ? (
                evidence()
              ) : (
                <Badge status="success" text={l("Listening", "监听中")} />
              )}
            </Descriptions.Item>
            {checkSteps.map((key) => (
              <Descriptions.Item key={key} label={names[key]}>
                {busy ? (
                  <Badge status="processing" text={l("Checking", "正在检查")} />
                ) : (
                  evidence(result?.[key])
                )}
              </Descriptions.Item>
            ))}
          </Descriptions>
          {result?.reason && (
            <Alert showIcon type="info" title={note[result.reason]} />
          )}
          {error && (
            <Alert
              showIcon
              type="warning"
              title={
                error === "busy"
                  ? l(
                      "Wait five seconds before checking again.",
                      "请等待五秒再试。",
                    )
                  : l(
                      "Check unavailable. Refresh listener status and try again.",
                      "诊断暂不可用，请刷新监听状态后重试。",
                    )
              }
            />
          )}
          {checked && (
            <Typography.Text type="secondary">
              {l("Checked at ", "诊断时间 ")}
              {checked.toLocaleTimeString(locale)}
            </Typography.Text>
          )}
        </Flex>
      </Modal>
    </>
  );
}
