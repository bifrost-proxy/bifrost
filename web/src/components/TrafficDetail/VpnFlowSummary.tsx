import { Descriptions } from "antd";
import { useI18n } from "../../i18n";
import type { TrafficRecord } from "../../types";

export default function VpnFlowSummary({ record }: { record: TrafficRecord }) {
  const { t } = useI18n();
  const { vpn, client_ip: ip } = record;
  if (!vpn) return null;
  const client = ip.includes(":") ? "[" + ip + "]" : ip;
  return (
    <div
      data-testid="vpn-flow-summary"
      style={{ overflow: "auto", padding: 12 }}
    >
      <Descriptions bordered column={1} size="small">
        <Descriptions.Item label={t("traffic.column.client")}>
          {client}:{vpn.client_port}
          {vpn.tunnel_source && " → " + vpn.tunnel_source}
        </Descriptions.Item>
        <Descriptions.Item label={t("trafficDetail.overview.proxyPort")}>
          {record.listener_port}
        </Descriptions.Item>
        <Descriptions.Item label={t("traffic.column.account")}>
          {record.account_name || "-"}
        </Descriptions.Item>
        <Descriptions.Item label={t("traffic.column.device")}>
          {vpn.device_name ?? t("settings.usage.unbound")}
        </Descriptions.Item>
        <Descriptions.Item label={t("traffic.column.host")}>
          {record.url}
        </Descriptions.Item>
        <Descriptions.Item label={t("traffic.column.upload")}>
          {record.upload_bytes} B
        </Descriptions.Item>
        <Descriptions.Item label={t("traffic.column.download")}>
          {record.download_bytes} B
        </Descriptions.Item>
      </Descriptions>
    </div>
  );
}
