import { useCallback, useEffect, useState } from "react";
import {
  Alert,
  Button,
  Form,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Typography,
} from "antd";
import type { Api, Catalog, Fields } from "./model";
import { useI18n } from "../../i18n";
import { spaceRequest } from "./identity";
import styles from "./index.module.css";

type Role = {
  space: string;
  role: string;
  plugin: string;
  permissions: string[];
};
type Member = { space: string; subject: string; role: string };
type Binding = {
  space: string;
  subject: string;
  member: string;
  provider: string;
  binding: string;
};
type Policy = {
  space: string;
  subject: string;
  instance: string;
  permissions: string[];
};
type List = {
  roles: Role[];
  members: Member[];
  bindings: Binding[];
  overrides: Policy[];
};
type Preview = Omit<Binding, "binding"> & { role: string; challenge: string };
const options = (items: string[]) =>
  Array.from(new Set(items)).map((value) => ({ value, label: value }));
const required = [{ required: true }];

export default function SpacePanel({
  api,
  store,
  refresh,
  showToken,
}: {
  api: Api;
  store: Catalog;
  refresh: () => void;
  showToken: (s: string) => void;
}) {
  const zh = useI18n().locale === "zh-CN";
  const [acl, setAcl] = useState<List>();
  const [selected, setSelected] = useState("");
  const [command, setCommand] = useState("role");
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [form] = Form.useForm();
  const subject = Form.useWatch("subject", form);
  const instance = Form.useWatch("instance", form);
  const plugin = Form.useWatch("plugin", form);
  const reload = useCallback(async () => {
    try {
      setAcl(await api<List>({ op: "space", command: "list" }));
      setError("");
    } catch (e) {
      setAcl(undefined);
      setError(String(e));
    }
  }, [api]);
  useEffect(() => {
    void reload();
  }, [reload]);
  // Bindings must remain revocable even after the last plugin was removed.
  const spaces = options(
    [...store.instances, ...(acl?.members ?? [])].map((i) => i.space),
  );
  const space =
    spaces.find((option) => option.value === selected)?.value ??
    spaces[0]?.value;
  const inSpace = (item: { space: string }) => item.space === space;
  const items = store.instances.filter(inSpace);
  const roles = acl?.roles.filter(inSpace) ?? [];
  const members = acl?.members.filter(inSpace) ?? [];
  const grants = roles.filter(
    (r) => r.role === members.find((m) => m.subject === subject)?.role,
  );
  const target =
    command === "role" ? plugin : items.find((i) => i.id === instance)?.plugin;
  const definition = store.plugins?.find((p) => p.id === target);
  const policyOptions =
    definition?.mounts.map((p) => ({
      label: p.join(" + "),
      value: p.join(","),
    })) ?? [];
  const actions = [
    {
      value: "role",
      label: zh ? "1 · 设置角色权限" : "1 · Define role permissions",
    },
    {
      value: "assign",
      label: zh ? "2 · 添加成员或更改角色" : "2 · Add or reassign member",
    },
    {
      value: "bind",
      label: zh ? "3 · 绑定通道身份" : "3 · Link a provider identity",
    },
    {
      value: "override",
      label: zh ? "设置实例例外" : "Set instance exception",
    },
  ];
  async function send(body: Fields) {
    setBusy(true);
    setError("");
    try {
      const result = await api<Preview & { token?: string }>(body);
      if (result.challenge) {
        setPreview(result);
        return;
      }
      if (result.token) showToken(result.token);
      form.resetFields();
      await reload();
      refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  function revoke(command: string, fields: Fields) {
    return (
      <Popconfirm
        title={zh ? "确认撤销此授权？" : "Revoke this grant?"}
        onConfirm={() => send({ op: "space", command, ...fields })}
      >
        <Button danger size="small" disabled={busy}>
          {zh ? "撤销" : "Revoke"}
        </Button>
      </Popconfirm>
    );
  }
  return (
    <Space
      orientation="vertical"
      size="middle"
      style={{ width: "100%", overflowWrap: "anywhere" }}
    >
      <Typography.Text type="secondary">
        {zh
          ? "空间默认私有。角色适用于所选插件在该空间的所有现有和新实例。重设角色或重新分配成员会将相关例外设为禁止访问。"
          : "Private by default. A role applies to all current and future instances of the selected plugin in this space. Replacing a role or reassigning a member resets affected exceptions to deny."}
      </Typography.Text>
      <Select
        aria-label="Space"
        style={{ width: "100%" }}
        placeholder={zh ? "请先创建实例" : "Create an instance first"}
        options={spaces}
        value={space}
        disabled={busy}
        onChange={(s) => {
          setSelected(s);
          form.resetFields();
        }}
      />
      {error && <Alert type="error" title={error} />}
      {space && acl && (
        <>
          <Select
            aria-label={zh ? "管理操作" : "Manage access"}
            style={{ width: "100%" }}
            options={actions}
            value={command}
            disabled={busy}
            onChange={(c) => {
              setCommand(c);
              form.resetFields();
            }}
          />
          <Form
            key={command + ":" + space}
            preserve={false}
            form={form}
            layout="vertical"
            disabled={busy}
            onFinish={(v) => void send(spaceRequest(command, space, v))}
          >
            {command !== "role" && (
              <Form.Item
                name="subject"
                label={zh ? "空间成员 ID" : "Space member ID"}
                rules={required}
              >
                {command === "assign" ? (
                  <Input maxLength={80} />
                ) : (
                  <Select
                    options={options(members.map((m) => m.subject))}
                    onChange={() =>
                      form.resetFields(["instance", "permissions"])
                    }
                  />
                )}
              </Form.Item>
            )}
            {(command === "role" || command === "assign") && (
              <Form.Item
                name="role"
                label={zh ? "角色" : "Role"}
                rules={required}
              >
                {command === "role" ? (
                  <Input maxLength={80} />
                ) : (
                  <Select options={options(roles.map((r) => r.role))} />
                )}
              </Form.Item>
            )}
            {command === "role" && (
              <Form.Item
                name="plugin"
                label={zh ? "插件" : "Plugin"}
                rules={required}
              >
                <Select
                  options={options(
                    items.filter((i) => i.enabled).map((i) => i.plugin),
                  )}
                  onChange={() => form.resetFields(["permissions"])}
                />
              </Form.Item>
            )}
            {command === "bind" && (
              <>
                <Form.Item name="provider" label="Provider ID" rules={required}>
                  <Input maxLength={80} />
                </Form.Item>
                <Form.Item
                  name="member"
                  label={zh ? "通道用户 ID" : "Provider user ID"}
                  rules={required}
                >
                  <Input maxLength={160} />
                </Form.Item>
              </>
            )}
            {command === "override" && (
              <Form.Item
                name="instance"
                label={zh ? "实例" : "Instance"}
                rules={required}
              >
                <Select
                  options={options(
                    items
                      .filter((i) => grants.some((g) => g.plugin === i.plugin))
                      .map((i) => i.id),
                  )}
                  onChange={() => form.resetFields(["permissions"])}
                />
              </Form.Item>
            )}
            {(command === "role" || command === "override") && (
              <Form.Item
                name="permissions"
                label={zh ? "权限" : "Permissions"}
                rules={required}
              >
                <Select
                  options={
                    command === "role"
                      ? policyOptions
                      : [
                          {
                            value: ":inherit",
                            label: zh ? "继承角色" : "Inherit role",
                          },
                          {
                            value: ":deny",
                            label: zh ? "禁止访问" : "Deny access",
                          },
                          ...policyOptions,
                        ]
                  }
                />
              </Form.Item>
            )}
            <Button type="primary" htmlType="submit" loading={busy}>
              {command === "bind"
                ? zh
                  ? "预览绑定"
                  : "Preview binding"
                : zh
                  ? "保存"
                  : "Save"}
            </Button>
          </Form>
          <section>
            <Typography.Text strong>
              {zh ? "角色与成员" : "Roles and members"}
            </Typography.Text>
            {roles.map((r) => (
              <div className={styles.line} key={r.role + ":" + r.plugin}>
                <span>
                  {r.role} · {r.plugin} · {r.permissions.join(", ")}
                </span>
                {revoke("unrole", { space, role: r.role, plugin: r.plugin })}
              </div>
            ))}
            {members.map((m) => (
              <div className={styles.line} key={m.subject}>
                <span>
                  {m.subject} · {m.role}
                </span>
                {revoke("remove", { space, subject: m.subject })}
              </div>
            ))}
            {acl.bindings.filter(inSpace).map((b) => (
              <div className={styles.line} key={b.binding}>
                <span>
                  {b.subject} · {b.provider} / {b.member}
                </span>
                {revoke("unbind", { binding: b.binding })}
              </div>
            ))}
            {acl.overrides.filter(inSpace).map((o) => (
              <div className={styles.line} key={o.subject + ":" + o.instance}>
                <span>
                  {o.subject} · {o.instance} ·{" "}
                  {o.permissions.join(", ") || (zh ? "禁止访问" : "Denied")}
                </span>
              </div>
            ))}
            <Button size="small" onClick={() => void reload()}>
              {zh ? "刷新列表" : "Refresh list"}
            </Button>
          </section>
        </>
      )}
      <Modal
        destroyOnHidden
        open={!!preview}
        title={zh ? "确认通道身份" : "Confirm provider identity"}
        okText={zh ? "确认绑定" : "Confirm binding"}
        onCancel={() => setPreview(undefined)}
        onOk={() => {
          if (preview)
            void send({
              op: "space",
              command: "confirm",
              challenge: preview.challenge,
            });
          setPreview(undefined);
        }}
      >
        {preview && (
          <>
            <p>
              {preview.space} / {preview.subject} · {preview.role}
            </p>
            <p>
              {preview.provider} / {preview.member}
            </p>
            <Alert
              type="warning"
              title={
                zh
                  ? "请先通过可信渠道核实账号归属。绑定后该账号可访问成员已有的数据和权限。"
                  : "Verify account ownership independently. Linking grants access to this member’s existing data and permissions."
              }
            />
          </>
        )}
      </Modal>
    </Space>
  );
}
