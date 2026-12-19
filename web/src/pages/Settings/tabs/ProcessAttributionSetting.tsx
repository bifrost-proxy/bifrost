import { Flex, Switch, Typography, theme } from "antd";
import { useId } from "react";
import type { TrafficConfig } from "../../../api/config";
import { useI18n } from "../../../i18n";

export default function ProcessAttributionSetting({
  traffic,
  onChange,
}: {
  traffic?: TrafficConfig | null;
  onChange: (value: boolean) => void;
}) {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const hintId = useId();
  const effectiveId = useId();
  const source = traffic?.process_attribution_source;
  if (!source || !traffic.process_attribution) return null;
  const labels = {
    settings: t("settings.perf.processSettings"),
    startup: t("settings.perf.processStartup"),
    environment: t("settings.perf.processEnvironment"),
    rule: t("settings.perf.processRule"),
    unsupported: t("settings.perf.processUnsupported"),
  };
  const current =
    traffic.process_attribution_effective === "full"
      ? t("settings.perf.processFull")
      : t("settings.perf.processPolicy");
  const title = t("settings.perf.processDefault");
  return (
    <Flex vertical gap={6}>
      <Flex align="center" gap={16} justify="space-between">
        <Typography.Text strong>{title}</Typography.Text>
        <Switch
          aria-label={title}
          aria-describedby={`${effectiveId} ${hintId}`}
          data-testid="settings-process-attribution"
          checked={traffic.process_attribution === "full"}
          onChange={onChange}
          disabled={source === "unsupported"}
        />
      </Flex>
      <Typography.Text id={hintId} style={{ color: token.colorTextSecondary }}>
        {t("settings.perf.processHint")}
      </Typography.Text>
      <Typography.Text
        id={effectiveId}
        role="status"
        data-testid="settings-process-effective"
      >
        {t("settings.perf.processEffective")} · {current} · {labels[source]}
      </Typography.Text>
    </Flex>
  );
}
