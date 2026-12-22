import { useEffect, useMemo, useState } from "react";
import { Alert, Button, Flex, Input, Space, Table, Tag, Typography } from "antd";
import { ExperimentOutlined, EyeOutlined } from "@ant-design/icons";
import { explain, type Observed, type Policy } from "../../api/policy";
import { getApiErrorPayload } from "../../api/client";
import { useI18n, type TranslationKey } from "../../i18n";
import {
  collectSampleHosts,
  simulateDeviceHost,
  type DeviceView,
} from "./model";
import {
  RawSymbol,
  formatBytes,
  formatDnsLabel,
  formatEpochSeconds,
  formatTargetLabel,
} from "./helpers";

interface DualTrackPanelProps {
  doc: Policy;
  publishedRevision: number;
  dirty: boolean;
  device: DeviceView;
  observed: Observed | undefined;
}

const WARNING_KEY_MAP: Record<string, TranslationKey> = {
  fixed_exit_short_circuit: "policy.dual.simWarnFixed",
  shared_feeds_skip_ip: "policy.dual.simWarnSharedIp",
  remote_srs_client_only: "policy.dual.simWarnSrs",
  shared_feed_overlap_precedence: "policy.dual.simWarnFeedOverlap",
  shared_only_account_override_risk: "policy.dual.simWarnSharedOnly",
  version_mixed_drift: "policy.dual.simWarnMixed",
  listener_blocked_stale_cache: "policy.dual.simWarnBlocked",
};

export default function DualTrackPanel({
  doc,
  publishedRevision,
  dirty,
  device,
  observed,
}: DualTrackPanelProps) {
  const { t } = useI18n();
  const sampleHosts = useMemo(
    () => collectSampleHosts(doc, device),
    [device, doc],
  );
  const [simHost, setSimHost] = useState(
    () => sampleHosts[0] ?? "api.example.org",
  );
  const [explainBusy, setExplainBusy] = useState(false);
  const [explainError, setExplainError] = useState("");
  const [explainResult, setExplainResult] = useState<{
    host: string;
    target: string;
    matched?: string;
  } | null>(null);

  useEffect(() => {
    setSimHost(sampleHosts[0] ?? "api.example.org");
    setExplainResult(null);
    setExplainError("");
  }, [device.rowKey, sampleHosts]);

  const simulation = useMemo(
    () => simulateDeviceHost(doc, device, simHost),
    [device, doc, simHost],
  );

  const observedAccountRows = useMemo(
    () =>
      Object.entries(observed?.accounts ?? {}).map(([identity, row]) => ({
        identity,
        ...row,
      })),
    [observed],
  );

  async function runExplain(targetHost?: string) {
    const hostValue = (targetHost ?? simHost).trim();
    if (!device.id || !hostValue) return;
    setExplainBusy(true);
    setExplainError("");
    try {
      const response = await explain(device.protocol, device.id, hostValue);
      setExplainResult({
        host: hostValue,
        target: response.target,
        matched: response.matched,
      });
    } catch (error) {
      setExplainError(getApiErrorPayload(error).message);
      setExplainResult(null);
    } finally {
      setExplainBusy(false);
    }
  }

  return (
    <div className="policy-dual-track">
      <div
        className="policy-track-box policy-track-simulated"
        data-testid="policy-simulated-track"
      >
        <Flex
          align="center"
          justify="space-between"
          wrap
          gap={6}
          style={{ marginBottom: 6 }}
        >
          <Space size={6}>
            <span className="policy-pill policy-pill-blue">
              <ExperimentOutlined /> {t("policy.dual.simBadge")}
            </span>
            <Typography.Text strong>{t("policy.dual.simTitle")}</Typography.Text>
          </Space>
        </Flex>
        <Typography.Text
          type="secondary"
          style={{ display: "block", fontSize: 12, marginBottom: 8 }}
        >
          {t("policy.dual.simNote")}
        </Typography.Text>
        {dirty && (
          <Alert
            type="info"
            showIcon
            style={{ marginBottom: 8 }}
            title={t("policy.dual.simDraftNote", { rev: publishedRevision })}
          />
        )}
        <Space.Compact style={{ width: "100%", marginBottom: 8 }}>
          <Input
            aria-label={t("policy.dual.simInputAria")}
            value={simHost}
            placeholder={t("policy.dual.simPlaceholder")}
            onChange={(event) => {
              setSimHost(event.target.value);
              setExplainResult(null);
              setExplainError("");
            }}
            onPressEnter={() => void runExplain()}
          />
          <Button
            type="primary"
            loading={explainBusy}
            disabled={!simHost.trim() || !device.id}
            onClick={() => void runExplain()}
          >
            {t("policy.dual.simRun")}
          </Button>
        </Space.Compact>
        {sampleHosts.length > 0 && (
          <Space wrap size={4} style={{ marginBottom: 8 }}>
            {sampleHosts.map((sample) => (
              <Button
                key={sample}
                size="small"
                className="policy-mono"
                onClick={() => {
                  setSimHost(sample);
                  void runExplain(sample);
                }}
              >
                {sample}
              </Button>
            ))}
          </Space>
        )}
        {explainError && (
          <Alert
            type="error"
            showIcon
            style={{ marginBottom: 8 }}
            title={explainError}
          />
        )}
        {simulation.valid ? (
          <div
            className="policy-callout"
            style={{ background: "var(--policy-bg-surface)" }}
          >
            <dl className="policy-kv-list">
              <dt>{t("policy.dual.simLayer")}</dt>
              <dd>
                <Tag color={simulation.unmatched ? "orange" : "blue"}>
                  {t(`policy.simLayer.${simulation.layer}` as TranslationKey)}
                  {simulation.layerDetail ? ` · ${simulation.layerDetail}` : ""}
                </Tag>
              </dd>
              <dt>{t("policy.dual.simMatched")}</dt>
              <dd>
                <code className="policy-mono">
                  {simulation.matchedPattern || "—"}
                </code>
              </dd>
              <dt>{t("policy.dual.simClientRoute")}</dt>
              <dd>
                <strong>
                  {t(
                    `policy.clientRoute.${simulation.clientRouteKind}` as TranslationKey,
                  )}
                </strong>
                <RawSymbol
                  value={
                    simulation.unmatched
                      ? "final: DIRECT"
                      : simulation.clientRouteKind
                  }
                />
              </dd>
              <dt>{t("policy.dual.simClientDns")}</dt>
              <dd>{formatDnsLabel(simulation.clientDns, t)}</dd>
              <dt>{t("policy.dual.simTransport")}</dt>
              <dd>
                {simulation.noQuic === true
                  ? t("policy.transport.noQuic")
                  : simulation.noQuic === false
                    ? t("policy.transport.allowQuic")
                    : t("policy.transport.standard")}
                {simulation.ipv4Only === true
                  ? ` · ${t("policy.transport.ipv4Only")}`
                  : simulation.ipv4Only === false
                    ? ` · ${t("policy.transport.dualStack")}`
                    : ""}
              </dd>
              <dt>{t("policy.dual.simGatewayEst")}</dt>
              <dd>
                <strong>{formatTargetLabel(simulation.gatewayTarget, t)}</strong>
                <RawSymbol value={simulation.gatewayTarget} />
              </dd>
              <dt>
                {t("policy.dual.simGatewayApi", { rev: publishedRevision })}
              </dt>
              <dd>
                {explainResult && explainResult.host === simHost.trim() ? (
                  <Tag color="cyan" data-testid="policy-explain-api-result">
                    {[explainResult.matched, explainResult.target]
                      .filter(Boolean)
                      .join(" → ")}
                  </Tag>
                ) : (
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {device.id
                      ? t("policy.dual.simApiPending")
                      : t("policy.dual.simNoDevice")}
                  </Typography.Text>
                )}
              </dd>
            </dl>
            {simulation.warnings.length > 0 && (
              <div
                className="policy-callout policy-callout-amber"
                style={{ marginTop: 6 }}
              >
                {simulation.warnings.map((warningCode) => {
                  const key = WARNING_KEY_MAP[warningCode];
                  return (
                    <div key={warningCode}>{key ? t(key) : warningCode}</div>
                  );
                })}
              </div>
            )}
          </div>
        ) : null}
      </div>

      <div
        className="policy-track-box policy-track-observed"
        data-testid="policy-observed-track"
      >
        <Flex
          align="center"
          justify="space-between"
          wrap
          gap={6}
          style={{ marginBottom: 6 }}
        >
          <Space size={6}>
            <span className="policy-pill policy-pill-teal">
              <EyeOutlined /> {t("policy.dual.obsBadge")}
            </span>
            <Typography.Text strong>{t("policy.dual.obsTitle")}</Typography.Text>
          </Space>
        </Flex>
        <Typography.Text
          type="secondary"
          style={{ display: "block", fontSize: 12, marginBottom: 10 }}
        >
          {t("policy.dual.obsNote")}
        </Typography.Text>
        <dl className="policy-kv-list" style={{ marginBottom: 10 }}>
          <dt>{t("policy.dual.obsConn")}</dt>
          <dd>
            <strong>
              {device.online
                ? t("policy.table.online")
                : t("policy.table.offline")}
            </strong>{" "}
            · <code className="policy-mono">{device.ip || "—"}</code> ·{" "}
            {formatEpochSeconds(device.last)}
          </dd>
          <dt>{t("policy.dual.obsTraffic")}</dt>
          <dd className="policy-mono">
            ↑ {formatBytes(device.up)} / ↓ {formatBytes(device.down)}
          </dd>
          <dt>{t("policy.dual.obsDecisions", { rev: publishedRevision })}</dt>
          <dd>
            <strong>{device.observed?.decisions ?? 0}</strong>
          </dd>
          <dt>{t("policy.dual.obsLastSet")}</dt>
          <dd>
            <code className="policy-mono">
              {device.observed?.last_set || "—"}
            </code>
          </dd>
          <dt>{t("policy.dual.obsLastTarget")}</dt>
          <dd>
            <strong>
              {device.observed
                ? formatTargetLabel(device.observed.last_target, t)
                : "—"}
            </strong>
            <RawSymbol value={device.observed?.last_target} />
          </dd>
        </dl>
        <div className="policy-callout">{t("policy.dual.obsBoundary")}</div>
        {observedAccountRows.length > 0 && (
          <details className="policy-fold">
            <summary>
              {t("policy.dual.obsAllFold", {
                count: observedAccountRows.length,
              })}
            </summary>
            <div style={{ padding: 8 }}>
              <Table
                size="small"
                rowKey="identity"
                pagination={false}
                scroll={{ x: "max-content" }}
                dataSource={observedAccountRows}
                columns={[
                  { title: t("policy.field.user"), dataIndex: "identity" },
                  {
                    title: t("policy.config.diagnoseDecisions"),
                    dataIndex: "decisions",
                  },
                  {
                    title: t("policy.config.diagnoseLastSet"),
                    dataIndex: "last_set",
                    render: (value?: string) => value || "—",
                  },
                  {
                    title: t("policy.config.diagnoseLastTarget"),
                    dataIndex: "last_target",
                  },
                ]}
              />
            </div>
          </details>
        )}
      </div>
    </div>
  );
}
