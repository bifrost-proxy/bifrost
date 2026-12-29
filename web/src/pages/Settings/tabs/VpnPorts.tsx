import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import {
  Alert,
  Button,
  Card,
  Col,
  InputNumber,
  Row,
  Space,
  Typography,
  message,
} from "antd";
import { useI18n } from "../../../i18n";
import {
  applyPorts,
  loadPorts,
  listeners,
  validPorts,
  type Settings,
  type Ports,
} from "../../../api/vpn";

export default function VpnPorts({ onApplied }: { onApplied: () => void }) {
  const { t } = useI18n();
  const [current, setCurrent] = useState<Settings>();
  const [draft, setDraft] = useState<Ports>();
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    const ctrl = new AbortController();
    setLoading(true);
    loadPorts(ctrl.signal)
      .then((data) => {
        if (!ctrl.signal.aborted) {
          setCurrent(data);
          setDraft(data.ports);
          setFailed(false);
        }
      })
      .catch(() => {
        if (!ctrl.signal.aborted) setFailed(true);
      })
      .finally(() => {
        if (!ctrl.signal.aborted) setLoading(false);
      });
    return () => ctrl.abort();
  }, [reload]);
  if (!current?.mode || !draft) return null;
  const active = listeners.filter(
    ([key]) => current.mode === "vpn" || key === "https_port",
  );
  const valid = validPorts(current.mode, draft);
  const changed = active.some(([key]) => current.ports[key] !== draft[key]);
  return (
    <Card
      size="small"
      title={t("settings.access.vpnPorts")}
      extra={current.mode === "vpn" && (
        <Link to="/policy?view=private-network" data-testid="vpn-private-network-link">
          {t("policy.privateNetwork.title")}
        </Link>
      )}
      data-testid="vpn-ports"
    >
      <Space direction="vertical" style={{ width: "100%" }} size="middle">
        <details data-testid="vpn-client">
          <summary style={{ cursor: "pointer" }}>
            {t("settings.access.vpnClient")}
          </summary>
          <Link to="/vpn-client">{t("toolbox.tool.vpnClient.title")}</Link>
          <Typography.Paragraph>{t("settings.access.vpnClientHint")}</Typography.Paragraph>
          <Typography.Text code copyable>
            bifrost vpn open
          </Typography.Text>
          <Typography.Text code copyable>bifrost vpn manage</Typography.Text>
          <Typography.Paragraph>{t("settings.access.vpnClientService")}</Typography.Paragraph>
          <Typography.Text code copyable>bifrost vpn service dashboard</Typography.Text>
        </details>
        <Row gutter={[20, 12]}>
          {active.map(([key, label, network]) => (
            <Col key={key} xs={24} md={12} xl={8}>
              <label htmlFor={key}>
                {label}{" "}
                <Typography.Text type="secondary">{network}</Typography.Text>
              </label>
              <InputNumber
                id={key}
                disabled={loading}
                value={draft[key] || null}
                style={{ width: "100%", marginTop: 4 }}
                controls={false}
                onChange={(value) => setDraft({ ...draft, [key]: value ?? 0 })}
              />
            </Col>
          ))}
        </Row>
        <Typography.Text type="secondary">
          {t("settings.access.vpnHint")}
        </Typography.Text>
        {(!valid || failed) && (
          <Alert
            showIcon
            type="error"
            message={t(
              valid ? "settings.access.vpnError" : "settings.access.vpnInvalid",
            )}
          />
        )}
        <Space>
          <Button
            type="primary"
            disabled={!valid || !changed}
            loading={loading}
            onClick={async () => {
              setLoading(true);
              try {
                const next = await applyPorts(current.ports, draft);
                setCurrent(next);
                setDraft(next.ports);
                setFailed(false);
                onApplied();
                message.success(t("settings.access.vpnSaved"));
              } catch {
                setFailed(true);
              } finally {
                setLoading(false);
              }
            }}
          >
            {t("settings.access.vpnApply")}
          </Button>
          <Button disabled={loading} onClick={() => setReload(reload + 1)}>
            {t("settings.access.vpnReload")}
          </Button>
        </Space>
      </Space>
    </Card>
  );
}
