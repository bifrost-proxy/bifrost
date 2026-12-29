import {
  Alert,
  Button,
  Card,
  Collapse,
  Flex,
  Popconfirm,
  Select,
  Space,
  Switch,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import type { LivePolicy, Operation } from "./model";

export default function LiveRules({
  data,
  busy,
  submit,
}: {
  data: LivePolicy;
  busy: boolean;
  submit: (op: Operation) => void;
}) {
  const { t } = useI18n();
  const { refresh: r, outbounds: items } = data;
  const reason: Record<string, string> = {
    manual: t("vpnClient.manual"),
    timer: t("vpnClient.timer"),
    startup: t("vpnClient.startup"),
    protocol: t("vpnClient.nodeChange"),
    rule: t("vpnClient.ruleChange"),
    selection: t("vpnClient.selectionChange"),
    reconnect: t("vpnClient.reconnect"),
  };
  const updating = r.loading || r.pending;
  const toggle = (
    action: "set_rule" | "set_node",
    index: number,
    enabled: boolean,
  ) => (
    <Popconfirm
      title={t("vpnClient.changeRoute")}
      onConfirm={() => submit({ action, index, enabled: !enabled })}
      disabled={busy}
    >
      <Switch
        aria-label={action + " " + index}
        size="small"
        disabled={busy}
        checked={enabled}
      />
    </Popconfirm>
  );
  return (
    <Card
      size="small"
      title={t("vpnClient.live")}
      extra={
        <Button
          disabled={busy || updating}
          onClick={() => submit({ action: "refresh_rules" })}
        >
          {t(updating ? "vpnClient.updating" : "vpnClient.refreshRules")}
        </Button>
      }
    >
      <Flex vertical gap={10}>
        {r.failed && (
          <Alert type="warning" message={t("vpnClient.refreshFailed")} />
        )}
        <Typography.Text type="secondary">
          {t("vpnClient.applied")} ·{" "}
          {new Date(r.last_success * 1000).toLocaleString()} · v{r.applied} ·{" "}
          {reason[r.reason] ?? r.reason}
        </Typography.Text>
        {!!data.feeds?.length && (
          <Collapse
            size="small"
            items={[
              {
                key: "feeds",
                label:
                  t("vpnClient.autoInterval") +
                  " · " +
                  (data.interval_seconds ?? 900) +
                  " s",
                children: data.feeds.map((feed) => (
                  <div key={feed.tag}>
                    {feed.tag} · {feed.http_client ?? "—"} ·{" "}
                    {t("vpnClient.sourceInterval")}{" "}
                    {feed.update_interval ?? "—"}
                  </div>
                )),
              },
            ]}
          />
        )}
        {items.map((o) => (
          <Flex
            key={o.index}
            wrap
            align="center"
            justify="space-between"
            gap={6}
          >
            <Space>
              <Typography.Text strong>{o.tag}</Typography.Text>
              <Typography.Text type="secondary">
                {o.type}
                {o.detour != null ? " via " + items[o.detour]?.tag : ""}
                {o.latency_ms != null ? " · " + o.latency_ms + " ms" : ""}
              </Typography.Text>
            </Space>
            {o.type === "selector" ? (
              <Select
                aria-label={o.tag}
                disabled={busy}
                value={o.selected}
                style={{ minWidth: 130 }}
                onChange={(member) =>
                  submit({ action: "select_member", group: o.index, member })
                }
                options={o.members?.map((m) => ({
                  value: m,
                  label: items[m]?.tag,
                  disabled: !items[m]?.enabled,
                }))}
              />
            ) : o.type === "urltest" ? (
              <Space>
                {items[o.selected!]?.tag}
                <Button
                  size="small"
                  disabled={busy}
                  onClick={() => submit({ action: "test_groups" })}
                >
                  {t("vpnClient.testNow")}
                </Button>
              </Space>
            ) : o.type !== "direct" ? (
              toggle("set_node", o.index, o.enabled)
            ) : null}
          </Flex>
        ))}
        <Typography.Text type="secondary">
          {t("vpnClient.sessionHint")}
        </Typography.Text>
        {data.rules.length > 0 && (
          <Collapse
            size="small"
            items={[
              {
                key: "rules",
                label: t("vpnClient.rules") + " · " + data.rules.length,
                children: data.rules.map((rule) => (
                  <Flex key={rule.index} justify="space-between">
                    <span>
                      #{rule.index} ·{" "}
                      {rule.action.replace(
                        /^Via\((\d+)\)$/,
                        (_, i) => items[Number(i)]?.tag ?? rule.action,
                      )}
                    </span>
                    {!rule.locked &&
                      toggle("set_rule", rule.index, rule.enabled)}
                  </Flex>
                )),
              },
            ]}
          />
        )}
      </Flex>
    </Card>
  );
}
