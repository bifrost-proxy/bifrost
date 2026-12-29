import { Badge, Button, Card, Popconfirm, Space, Typography } from "antd";
import { useI18n } from "../../i18n";
import type { ManagerState } from "./model";

export default function ServiceCard({
  state,
  busy,
  selected,
  needsService,
  submit,
  personal,
}: {
  state: ManagerState;
  busy: boolean;
  selected: string;
  needsService: boolean;
  submit: (copy: boolean) => void;
  personal: () => void;
}) {
  const { t } = useI18n();
  const disabled = busy || state.running;
  const copy = !!selected && !state.system;
  const ready = state.system && !state.offline;
  return (
    <Card
      size="small"
      title={t("vpnClient.service")}
      extra={
        <Badge
          data-testid="vpn-service-status"
          status={state.offline ? "error" : ready ? "success" : "default"}
          text={t(
            state.offline
              ? "vpnClient.unreachable"
              : ready
                ? "vpnClient.online"
                : "vpnClient.local",
          )}
        />
      }
    >
      <Typography.Paragraph type="secondary">
        {t(
          state.offline
            ? "vpnClient.repairHelp"
            : ready
              ? "vpnClient.runningHelp"
              : "vpnClient.serviceHelp",
        )}
      </Typography.Paragraph>
      <Space wrap>
        {!ready && !needsService && (
          <Popconfirm
            title={t("vpnClient.setupAsk")}
            description={
              copy
                ? t("vpnClient.copy", {
                    name: selected,
                  })
                : undefined
            }
            onConfirm={() => submit(copy)}
            disabled={disabled}
          >
            <Button disabled={disabled} loading={busy} data-testid="vpn-setup">
              {t(state.offline ? "vpnClient.repair" : "vpnClient.enable")}
            </Button>
          </Popconfirm>
        )}
        {copy && (
          <Popconfirm
            title={t("vpnClient.existingAsk")}
            disabled={disabled}
            onConfirm={() => submit(false)}
          >
            <Button type="link" disabled={disabled} data-testid="vpn-existing">
              {t("vpnClient.existing")}
            </Button>
          </Popconfirm>
        )}
        {state.system && (
          <Button
            disabled={disabled}
            onClick={personal}
            data-testid="vpn-personal"
          >
            {t("vpnClient.personal")}
          </Button>
        )}
      </Space>
    </Card>
  );
}
