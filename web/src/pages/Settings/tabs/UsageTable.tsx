import { useEffect, useState } from "react";
import { Alert, Input, Segmented, Space, Table, Typography } from "antd";
import type { ColumnsType } from "antd/es/table";
import { get } from "../../../api/client";
import { useI18n } from "../../../i18n";

type Group = "accounts" | "devices" | "hosts" | "client_ips";
interface Counts {
  requests: number;
  flows: number;
  upload_bytes: number;
  download_bytes: number;
  upload_bps: number;
  download_bps: number;
}
interface UsageRow extends Counts {
  name: string | null;
  overflow: boolean;
}
type Snapshot = Record<Group, UsageRow[]> & { total: Counts; window_seconds: number };

export default function UsageTable({
  active,
  formatBytes,
  formatBytesRate,
}: {
  active: boolean;
  formatBytes: (bytes: number) => string;
  formatBytesRate: (rate: number) => string;
}) {
  const { t } = useI18n();
  const [group, setGroup] = useState<Group>("accounts");
  const [filter, setFilter] = useState("");
  const [data, setData] = useState<Snapshot>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    let timer: number;
    async function poll() {
      if (!document.hidden) {
        try {
          const snapshot = await get<Snapshot>("/metrics/usage");
          if (!cancelled) {
            setData(snapshot);
            setFailed(false);
          }
        } catch {
          if (!cancelled) setFailed(true);
        }
      }
      if (!cancelled) timer = window.setTimeout(poll, 1000);
    }
    void poll();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [active]);
  const names: Record<Group, string> = {
    accounts: t("settings.usage.accounts"),
    devices: t("settings.usage.devices"),
    hosts: t("settings.usage.hosts"),
    client_ips: t("settings.usage.ips"),
  };
  const label = (r: UsageRow) =>
    r.name ?? t(r.overflow ? "settings.usage.other" : "settings.usage.unbound");
  const numberColumn = (
    key: keyof Counts,
    title: string,
    format = (n: number) => n.toLocaleString(),
  ) => ({
    title,
    dataIndex: key,
    align: "right" as const,
    width: 116,
    sorter: (a: UsageRow, b: UsageRow) => a[key] - b[key],
    render: (n: number) => format(n),
  });
  const columns: ColumnsType<UsageRow> = [
    {
      title: names[group],
      key: "name",
      ellipsis: true,
      render: (_, row) => label(row),
      sorter: (a, b) => label(a).localeCompare(label(b)),
    },
    numberColumn("requests", t("settings.usage.requests")),
    numberColumn("flows", t("settings.usage.flows")),
    numberColumn("upload_bytes", t("settings.usage.up"), formatBytes),
    numberColumn("download_bytes", t("settings.usage.down"), formatBytes),
    numberColumn("upload_bps", t("settings.usage.upRate"), formatBytesRate),
    numberColumn("download_bps", t("settings.usage.downRate"), formatBytesRate),
  ];
  const rows = (data?.[group] ?? []).filter((r) =>
    label(r).toLowerCase().includes(filter.toLowerCase().trim()),
  );
  return (
    <Space data-testid="usage-panel" direction="vertical" size="middle" style={{ width: "100%" }}>
      <Typography.Text type="secondary">
        {t("settings.usage.hint", { seconds: data?.window_seconds ?? 3 })}
      </Typography.Text>
      {failed && <Alert type="warning" showIcon message={t("settings.usage.failure")} />}
      {data && (
        <Space wrap size="large">
          <strong>{t("settings.usage.total")}</strong>
          <span>
            {t("settings.usage.requests")} {data.total.requests.toLocaleString()}
          </span>
          <span>
            {t("settings.usage.flows")} {data.total.flows.toLocaleString()}
          </span>
          <span>
            ↑ {formatBytes(data.total.upload_bytes)} · {formatBytesRate(data.total.upload_bps)}
          </span>
          <span>
            ↓ {formatBytes(data.total.download_bytes)} · {formatBytesRate(data.total.download_bps)}
          </span>
        </Space>
      )}
      <Space wrap>
        <Segmented<Group>
          options={(Object.keys(names) as Group[]).map((value) => ({ value, label: names[value] }))}
          value={group}
          onChange={(value) => {
            setGroup(value);
            setFilter("");
          }}
        />
        <Input
          allowClear
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder={t("settings.usage.search")}
        />
      </Space>
      <Table<UsageRow>
        key={group}
        size="small"
        loading={!data && !failed}
        dataSource={rows}
        columns={columns}
        rowKey={(r) => JSON.stringify([r.name, r.overflow])}
        pagination={{ defaultPageSize: 10, showSizeChanger: true, hideOnSinglePage: true }}
        scroll={{ x: 920 }}
      />
    </Space>
  );
}
