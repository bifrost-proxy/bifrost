import AsyncPanel from "./AsyncPanel";
import { useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Collapse,
  Form,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Tag,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import type { Api, Catalog, Fields } from "./model";
import Lifecycle, { InstallReview } from "./Lifecycle";
import { preview, type Candidate } from "./release";
import SpacePanel from "./SpacePanel";
import { packageFiles } from "./identity";
import styles from "./index.module.css";

type Audit = {
  at: number;
  actor: string;
  action: string;
  target: string;
  outcome: string;
};
export default function Management({
  api,
  store,
  refresh,
}: {
  api: Api;
  store: Catalog;
  refresh: () => void;
}) {
  const { locale } = useI18n();
  const zh = locale === "zh-CN";
  const folder = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const [candidate, setCandidate] = useState<Candidate>();
  const [form] = Form.useForm();
  const instance = Form.useWatch("instance", form);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [token, setToken] = useState("");
  const [audit, setAudit] = useState<Audit[]>();
  const selected = store.plugins?.find(
    (p) => p.id === store.instances.find((i) => i.id === instance)?.plugin,
  );
  async function apply(body: Fields) {
    setBusy(true);
    setError("");
    try {
      const result = await api<{ token?: string }>(body);
      if (result.token) setToken(result.token);
      refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function install(files: File[]) {
    try {
      const selection: Candidate = {
        op: "install",
        package: await packageFiles(files),
      };
      preview(selection);
      setCandidate(selection);
    } catch (e) {
      setError(String(e));
    }
  }
  const options = (items: { id: string; enabled: boolean }[] = []) =>
    items.filter((i) => i.enabled).map((i) => ({ value: i.id, label: i.id }));
  return (
    <Space orientation="vertical" style={{ width: "100%" }} size="middle">
      <Typography.Text>
        {zh
          ? "选择 manifest.json、main.js 和可选的 view.js。仅安装可信本地包，兼容升级保留合法授权。"
          : "Select manifest.json, main.js and optional view.js. Use trusted packages only. Compatible upgrades keep valid grants."}
      </Typography.Text>
      <Space wrap>
        <input
          ref={picker}
          type="file"
          multiple
          hidden
          onChange={(e) => {
            void install(Array.from(e.target.files ?? []));
            e.target.value = "";
          }}
        />
        <input
          type="file"
          multiple
          hidden
          ref={folder}
          {...{ webkitdirectory: "" }}
          onChange={(e) => {
            void install(Array.from(e.target.files ?? []));
            e.target.value = "";
          }}
        />
        <Button loading={busy} onClick={() => folder.current?.click()}>
          {zh ? "安装目录（含 Skills）" : "Install folder with skills"}
        </Button>
        <Button
          type="primary"
          loading={busy}
          onClick={() => picker.current?.click()}
        >
          {zh ? "安装或升级" : "Install or upgrade"}
        </Button>
        <Button
          onClick={() =>
            api<Audit[]>({ op: "audit" })
              .then(setAudit)
              .catch((e) => setError(String(e)))
          }
        >
          {zh ? "操作历史" : "Audit log"}
        </Button>
      </Space>
      {candidate && (
        <InstallReview
          api={api}
          candidate={candidate}
          refresh={refresh}
          close={() => setCandidate(undefined)}
        />
      )}
      <Lifecycle api={api} store={store} refresh={refresh} />
      {error && <Alert type="error" title={error} />}
      {store.plugins?.map((p) => (
        <Card size="small" key={p.id}>
          <div className={styles.line}>
            <Space wrap>
              {p.title}
              <Tag>
                {p.id} · {p.version}
              </Tag>
            </Space>
            <Space>
              <Button
                disabled={busy}
                onClick={() =>
                  apply({ op: p.enabled ? "disable" : "enable", plugin: p.id })
                }
              >
                {p.enabled ? (zh ? "停用" : "Disable") : zh ? "启用" : "Enable"}
              </Button>
              <Popconfirm
                title={
                  zh
                    ? "卸载并撤销授权，保留实例数据和备份？"
                    : "Uninstall and revoke grants, keeping data and backups?"
                }
                onConfirm={() => apply({ op: "uninstall", plugin: p.id })}
              >
                <Button danger>{zh ? "卸载" : "Uninstall"}</Button>
              </Popconfirm>
            </Space>
          </div>
        </Card>
      ))}
      <Collapse
        items={[
          {
            key: "async",
            label: zh ? "事件与异步任务" : "Events and jobs",
            children: <AsyncPanel api={api} store={store} />,
          },
          {
            key: "create",
            label: zh ? "创建实例" : "Create instance",
            children: (
              <Form
                layout="vertical"
                onFinish={(v) => apply({ ...v, op: "create" })}
              >
                <Form.Item
                  name="plugin"
                  label={zh ? "插件" : "Plugin"}
                  rules={[{ required: true }]}
                >
                  <Select options={options(store.plugins)} />
                </Form.Item>
                <Form.Item
                  name="space"
                  label="Space"
                  rules={[{ required: true }]}
                >
                  <Input />
                </Form.Item>
                <Form.Item
                  name="instance"
                  label={zh ? "实例 ID" : "Instance ID"}
                  rules={[{ required: true }]}
                >
                  <Input />
                </Form.Item>
                <Button loading={busy} htmlType="submit">
                  {zh ? "创建" : "Create"}
                </Button>
              </Form>
            ),
          },
          {
            key: "space",
            label: zh ? "空间权限与身份" : "Space access and identities",
            children: (
              <SpacePanel
                api={api}
                store={store}
                refresh={refresh}
                showToken={setToken}
              />
            ),
          },
          {
            key: "mount",
            label: zh ? "成员与挂载" : "Members and mounts",
            children: (
              <>
                {store.mounts?.map((m) => (
                  <div className={styles.line} key={m.id}>
                    <span>
                      {m.instance} · {m.provider} / {m.member} ·{" "}
                      {m.permissions.join(", ")}
                    </span>
                    <Button
                      danger
                      onClick={() => apply({ op: "unmount", mount: m.id })}
                    >
                      {zh ? "撤销" : "Revoke"}
                    </Button>
                  </div>
                ))}
                <Form
                  form={form}
                  layout="vertical"
                  onFinish={(v) =>
                    apply({
                      ...v,
                      permissions: v.permissions.split(","),
                      op: "mount",
                    })
                  }
                >
                  <Form.Item
                    name="instance"
                    label={zh ? "实例" : "Instance"}
                    rules={[{ required: true }]}
                  >
                    <Select
                      options={options(store.instances)}
                      onChange={() => form.resetFields(["permissions"])}
                    />
                  </Form.Item>
                  {["provider", "member"].map((k) => (
                    <Form.Item
                      key={k}
                      name={k}
                      label={k + " ID"}
                      rules={[{ required: true }]}
                    >
                      <Input />
                    </Form.Item>
                  ))}
                  <Form.Item
                    name="permissions"
                    label={zh ? "权限" : "Permissions"}
                    rules={[{ required: true }]}
                  >
                    <Select
                      options={selected?.mounts.map((grant) => ({
                        value: grant.join(","),
                        label: grant.join(" + "),
                      }))}
                    />
                  </Form.Item>
                  <Button loading={busy} htmlType="submit">
                    {zh ? "设置或替换授权" : "Grant or replace access"}
                  </Button>
                </Form>
              </>
            ),
          },
        ]}
      />
      <Modal
        destroyOnHidden
        open={!!token}
        onCancel={() => setToken("")}
        footer={null}
        title={
          zh
            ? "请安全保管成员凭据，仅显示一次"
            : "Save this member token securely. Shown once."
        }
      >
        <Typography.Paragraph copyable>{token}</Typography.Paragraph>
      </Modal>
      <Modal
        open={!!audit}
        onCancel={() => setAudit(undefined)}
        footer={null}
        title={zh ? "操作历史" : "Audit log"}
      >
        {audit?.map((entry, i) => (
          <p key={i}>
            {new Date(entry.at * 1000).toLocaleString()} · {entry.action} /{" "}
            {entry.target} · {entry.outcome}
            <br />
            <Typography.Text type="secondary">{entry.actor}</Typography.Text>
          </p>
        ))}
      </Modal>
    </Space>
  );
}
