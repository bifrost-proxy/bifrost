import { useEffect, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Flex,
  Input,
  Modal,
  Space,
  Table,
  Tag,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import { getApiErrorPayload } from "../../api/client";
import {
  changeDevice,
  loadPrivateNetwork,
  loadPrivateServices,
  type Accounts,
  type Device,
  type PrivateNetworkSnapshot,
  type ServiceDirectory,
} from "../../api/policy";
import { allowedSources, parseServices } from "./serviceRules";

export default function PrivateServices({
  data,
  refresh,
  disabled,
}: {
  data: Accounts;
  refresh: () => Promise<void>;
  disabled: boolean;
}) {
  const { locale } = useI18n();
  const l = (en: string, zh: string) => (locale === "zh-CN" ? zh : en);
  const title = l("Service discovery", "服务发现");
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<{
    directory: ServiceDirectory;
    policy: PrivateNetworkSnapshot;
  }>();
  const [edit, setEdit] = useState<{
    id: string;
    name: string;
    value: string;
    revision: number;
  }>();
  const [error, setError] = useState("");
  const [saveError, setSaveError] = useState("");
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    if (!open) return;
    let active = true;
    let timer: number;
    async function load() {
      try {
        const [directory, policy] = await Promise.all([
          loadPrivateServices(),
          loadPrivateNetwork(),
        ]);
        if (active) {
          setView({ directory, policy });
          setError("");
        }
      } catch (e) {
        if (active) {
          setView(undefined);
          setError(getApiErrorPayload(e).message);
        }
      }
      if (active) timer = window.setTimeout(load, 5000);
    }
    void load();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [open, data.revision]);
  const peers = data.rows.filter(
    (r) => r.managed && r.protocol === "wireguard",
  );
  const names = new Map(peers.map((r) => [r.id, r.name]));
  const specs = edit && parseServices(edit.value);
  const conflict = !!edit && data.revision !== edit.revision;
  async function save() {
    if (!edit || !specs || conflict) return;
    setSaving(true);
    try {
      await changeDevice(edit.revision, {
        action: "set_services",
        id: edit.id,
        services: specs,
      });
      setEdit(undefined);
      setView(undefined);
    } catch (e) {
      setSaveError(getApiErrorPayload(e).message);
    } finally {
      await refresh();
      setSaving(false);
    }
  }
  return (
    <>
      <Button
        disabled={disabled}
        onClick={() => {
          setOpen(true);
          setView(undefined);
        }}
      >
        {title}
      </Button>
      <Modal
        open={open}
        width={850}
        title={title}
        footer={null}
        onCancel={() => setOpen(false)}
      >
        <Flex vertical gap={12}>
          <Typography.Text type="secondary">
            {l(
              "Publish named services when devices come online. Discovery follows the private network grants. Port health is not checked.",
              "设备在线时自动发布指定服务。发现范围遵循私网授权，未探测应用端口健康状态。",
            )}
          </Typography.Text>
          {error && <Alert type="error" title={error} />}
          {view && !view.directory.available && (
            <Alert
              type="warning"
              title={l("Private directory inactive", "私网服务目录未启用")}
            />
          )}
          <Table<Device>
            size="small"
            pagination={false}
            rowKey="id"
            loading={!view && !error}
            scroll={{ x: 640 }}
            dataSource={peers}
            columns={[
              {
                title: l("Device", "设备"),
                render: (_, row) => (
                  <Flex vertical>
                    <Space>
                      <Badge status={row.online ? "success" : "default"} />
                      <Typography.Text strong>{row.name}</Typography.Text>
                    </Space>
                    <Typography.Text type="secondary">
                      {row.private_ip} ·{" "}
                      {row.online ? l("Online", "在线") : l("Offline", "离线")}
                    </Typography.Text>
                  </Flex>
                ),
              },
              {
                title: l("Services · granted sources", "服务 · 获授权的来源"),
                render: (_, row) => {
                  if (!view) return "—";
                  const active = view.directory.records.filter(
                    (x) => x.device_id === row.id,
                  );
                  const configured = data.auto_services?.[row.id] ?? [];
                  const all = [
                    ...configured,
                    ...active.filter(
                      (a) =>
                        !configured.some(
                          (s) =>
                            s.service === a.service &&
                            s.transport === a.transport &&
                            s.port === a.port,
                        ),
                    ),
                  ];
                  return all.length ? (
                    <Flex vertical gap={6}>
                      {all.map((s) => {
                        const live = active.some(
                          (a) =>
                            a.service === s.service &&
                            a.transport === s.transport &&
                            a.port === s.port,
                        );
                        const sources = allowedSources(
                          view.policy,
                          row.id,
                          s,
                        ).map((id) => names.get(id) ?? id.slice(0, 8));
                        return (
                          <Space
                            key={[s.service, s.transport, s.port].join("-")}
                            wrap
                          >
                            <Tag color={live ? "green" : "default"}>
                              {s.service} · {s.transport.toUpperCase()} {s.port}
                            </Tag>
                            <Typography.Text type="secondary">
                              {!live
                                ? l("Pending", "未发布")
                                : configured.includes(s)
                                  ? l("Automatic", "自动")
                                  : l("Temporary", "临时")}
                            </Typography.Text>
                            <Typography.Text>
                              {sources.join(", ") || l("No grants", "未授权")}
                            </Typography.Text>
                          </Space>
                        );
                      })}
                    </Flex>
                  ) : (
                    "—"
                  );
                },
              },
              {
                title: l("Registration", "登记"),
                render: (_, row) => (
                  <Button
                    size="small"
                    disabled={
                      disabled ||
                      !view ||
                      (!view.directory.available &&
                        !data.auto_services?.[row.id])
                    }
                    onClick={() => {
                      setSaveError("");
                      setEdit({
                        revision: data.revision,
                        id: row.id,
                        name: row.name,
                        value: (data.auto_services?.[row.id] ?? [])
                          .map((s) =>
                            [s.service, s.transport, s.port].join(":"),
                          )
                          .join("\n"),
                      });
                    }}
                  >
                    {l("Configure", "配置")}
                  </Button>
                ),
              },
            ]}
          />
        </Flex>
      </Modal>
      <Modal
        open={!!edit}
        title={l("Automatic services", "自动登记服务") + " · " + edit?.name}
        onCancel={() => setEdit(undefined)}
        onOk={() => void save()}
        confirmLoading={saving}
        okButtonProps={{
          disabled:
            disabled ||
            conflict ||
            !specs ||
            (!specs.length && !data.auto_services?.[edit?.id ?? ""]),
        }}
      >
        <Flex vertical gap={10}>
          <Typography.Text>
            {l(
              "One name:protocol:port per line, up to 8. Use existing receiver ports. Clear all lines to stop automatic registration.",
              "每行填写 服务名:协议:端口，最多 8 条。使用设备已有接收端口，清空即停止自动登记。",
            )}
          </Typography.Text>
          <Input.TextArea
            aria-label={l("Service entries", "服务条目")}
            placeholder={"sill:tcp:7455\nhttp:tcp:8080"}
            rows={4}
            value={edit?.value}
            disabled={saving}
            onChange={(event) =>
              edit && setEdit({ ...edit, value: event.target.value })
            }
          />
          {edit && !specs && (
            <Alert
              type="warning"
              title={l(
                "Check the service format, duplicates and port range.",
                "请检查服务格式、重复记录和端口范围。",
              )}
            />
          )}
          {conflict && (
            <Alert
              type="warning"
              title={l(
                "Devices changed. Reopen this editor.",
                "设备已变化，请重新打开编辑框。",
              )}
            />
          )}
          {saveError && <Alert type="error" title={saveError} />}
        </Flex>
      </Modal>
    </>
  );
}
