import { useState, useImperativeHandle, type Ref } from "react";
import {
  Button,
  Checkbox,
  Form,
  Input,
  Popconfirm,
  Select,
  Space,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import {
  defaults,
  modes,
  ports,
  split,
  type Operation,
  type Profile,
  type Selection,
} from "./model";

export default function Settings({
  profile,
  system,
  needsService,
  draft,
  disabled,
  submit,
}: {
  profile: Profile;
  system: boolean;
  needsService: boolean;
  draft: Ref<() => Selection | null>;
  disabled: boolean;
  submit: (operation: Operation) => void;
}) {
  const { t } = useI18n();
  const initial = defaults(profile);
  const [mode, setMode] = useState(initial.mode);
  const [auto, setAuto] = useState(initial.auto);
  const [direct, setDirect] = useState(initial.direct.join(", "));
  const [outbound, setOutbound] = useState(initial.outbound_only);
  const [tcp, setTcp] = useState(initial.listen_tcp.join(", "));
  const [udp, setUdp] = useState(initial.listen_udp.join(", "));
  const inbound = profile.private && !outbound;
  const listen_tcp = inbound ? ports(tcp) : [];
  const listen_udp = inbound ? ports(udp) : [];
  const invalid = !listen_tcp || !listen_udp;
  const settings =
    listen_tcp && listen_udp
      ? {
          profile: profile.name,
          mode,
          auto,
          direct: mode === "smart" ? split(direct) : [],
          outbound_only: profile.private && outbound,
          listen_tcp,
          listen_udp,
        }
      : null;
  useImperativeHandle(draft, () => () => settings);
  function apply(action: "save" | "connect") {
    if (!settings) return;
    if (action === "connect" && needsService)
      return submit({ action: "setup", settings, connect: true });
    submit({ action, settings });
  }
  return (
    <Form layout="vertical" disabled={disabled}>
      <Form.Item label={t("vpnClient.mode")} htmlFor="vpn-mode">
        <Select
          id="vpn-mode"
          value={mode}
          onChange={setMode}
          options={modes(profile).map((value) => ({
            value,
            label: t(`vpnClient.${value}`),
          }))}
        />
      </Form.Item>
      {mode === "smart" && (
        <Form.Item label={t("vpnClient.direct")} htmlFor="vpn-direct">
          <Input
            id="vpn-direct"
            value={direct}
            placeholder="192.0.2.0/24"
            onChange={(e) => setDirect(e.target.value)}
          />
        </Form.Item>
      )}
      {profile.private && (
        <details style={{ marginBottom: 16 }}>
          <summary style={{ cursor: "pointer", marginBottom: 12 }}>
            {t("vpnClient.inbound")}
          </summary>
          <Checkbox
            checked={outbound}
            onChange={(e) => setOutbound(e.target.checked)}
          >
            {t("vpnClient.only")}
          </Checkbox>
          {inbound && (
            <>
              <Typography.Paragraph type="secondary">
                {t("vpnClient.aclHint")}
              </Typography.Paragraph>
              {(
                [
                  ["TCP", tcp, setTcp],
                  ["UDP", udp, setUdp],
                ] as const
              ).map(([protocol, value, setValue]) => (
                <Form.Item
                  key={protocol}
                  label={t("vpnClient.ports", { protocol })}
                  htmlFor={"vpn-" + protocol}
                  validateStatus={ports(value) ? "" : "error"}
                  help={ports(value) ? undefined : t("vpnClient.badPorts")}
                >
                  <Input
                    id={"vpn-" + protocol}
                    value={value}
                    onChange={(e) => setValue(e.target.value)}
                  />
                </Form.Item>
              ))}
            </>
          )}
        </details>
      )}
      <Form.Item>
        <Checkbox checked={auto} onChange={(e) => setAuto(e.target.checked)}>
          {t(system ? "vpnClient.boot" : "vpnClient.auto")}
        </Checkbox>
      </Form.Item>
      <Space wrap>
        <Popconfirm
          title={t(
            needsService ? "vpnClient.setupAsk" : "vpnClient.confirmConnect",
          )}
          description={
            needsService
              ? t("vpnClient.copyConnect", { name: profile.name })
              : undefined
          }
          onConfirm={() => apply("connect")}
          disabled={disabled || invalid}
        >
          <Button
            type="primary"
            disabled={disabled || invalid}
            data-testid="vpn-connect"
          >
            {t(needsService ? "vpnClient.continue" : "vpnClient.connect")}
          </Button>
        </Popconfirm>
        <Button
          disabled={disabled || invalid}
          onClick={() => apply("save")}
          data-testid="vpn-save"
        >
          {t("vpnClient.save")}
        </Button>
        <Popconfirm
          title={t("vpnClient.removeAsk", { name: profile.name })}
          onConfirm={() => submit({ action: "remove", name: profile.name })}
          disabled={disabled}
        >
          <Button danger data-testid="vpn-remove">
            {t("vpnClient.remove")}
          </Button>
        </Popconfirm>
      </Space>
    </Form>
  );
}
