import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Drawer,
  Empty,
  Form,
  Input,
  Space,
  Spin,
  Tag,
  Tabs,
  Typography,
  theme,
} from "antd";
import {
  AppstoreOutlined,
  ArrowRightOutlined,
  LockOutlined,
  SettingOutlined,
} from "@ant-design/icons";
import { useI18n } from "../../i18n";
import ToolboxBreadcrumb from "../../components/ToolboxBreadcrumb";
import type { Catalog } from "./model";
import { connect } from "./connect";
import { buildBusinessAppUrl, launchBusinessApp } from "./launch";
import { isDesktopShell } from "../../runtime";
import Workspace from "./Workspace";
import Management from "./Management";
import Collections from "./Collections";
import styles from "./index.module.css";

export default function Plugins() {
  const { t, locale } = useI18n();
  const zh = locale === "zh-CN";
  const { token } = theme.useToken();
  const [secret, setSecret] = useState("");
  const title = t("toolbox.tool.plugins.title");
  return (
    <div className={styles.page}>
      <ToolboxBreadcrumb title={title} />
      <main
        className={styles.content}
        style={{ background: token.colorBgLayout }}
      >
        <div className={styles.body}>
          {!secret ? (
            <Card className={styles.unlock}>
              <AppstoreOutlined
                style={{ fontSize: 30, color: token.colorPrimary }}
              />
              <Typography.Title level={3}>{title}</Typography.Title>
              <Typography.Paragraph type="secondary">
                {zh
                  ? "输入成员或管理凭据。首次使用请在本机执行 bifrost plugin init 并保管输出。凭据仅在当前页面内存中使用。"
                  : "Enter your member or owner token. Run bifrost plugin init locally once and save its output. This page keeps the token in memory only."}
              </Typography.Paragraph>
              <Form
                onFinish={(v) => setSecret(v.token.trim())}
                layout="vertical"
              >
                <Form.Item
                  name="token"
                  label={zh ? "插件凭据" : "Plugin token"}
                  rules={[{ required: true, pattern: /^[a-f0-9]{64}$/ }]}
                >
                  <Input.Password
                    autoComplete="off"
                    prefix={<LockOutlined />}
                  />
                </Form.Item>
                <Button type="primary" htmlType="submit">
                  {zh ? "进入插件中心" : "Open plugins"}
                </Button>
              </Form>
            </Card>
          ) : (
            <Center secret={secret} lock={() => setSecret("")} />
          )}
        </div>
      </main>
    </div>
  );
}
function Center({ secret, lock }: { secret: string; lock: () => void }) {
  const { locale, t } = useI18n();
  const zh = locale === "zh-CN";
  const [instance, setInstance] = useState<string>();
  const api = useMemo(() => connect(secret), [secret]);
  const [opening, setOpening] = useState("");
  const [notice, setNotice] = useState("");
  const [store, setStore] = useState<Catalog>();
  const [error, setError] = useState("");
  const [manage, setManage] = useState(false);
  const seq = useRef(0);
  const refresh = useCallback(() => {
    const n = ++seq.current;
    api<Catalog>({ op: "list" })
      .then((next) => {
        if (n === seq.current) {
          setStore(next);
          setError("");
        }
      })
      .catch((e) => {
        if (n === seq.current) {
          setError(String(e));
          setStore(undefined);
        }
      });
  }, [api]);
  useEffect(() => {
    refresh();
    const timer = window.setInterval(refresh, 5000);
    window.addEventListener("bifrost-plugins-changed", refresh);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("bifrost-plugins-changed", refresh);
    };
  }, [refresh]);
  const item = store?.instances.find((i) => i.id === instance && i.enabled);
  return (
    <>
      <div className={styles.heading}>
        <Space wrap>
          {instance && (
            <Button onClick={() => setInstance(undefined)}>
              {zh ? "返回实例列表" : "Back to instances"}
            </Button>
          )}
          <AppstoreOutlined />
          <Typography.Title style={{ margin: 0 }} level={4}>
            {t("toolbox.tool.plugins.title")}
          </Typography.Title>
          {store && <Tag>{store.role}</Tag>}
        </Space>
        <Space wrap>
          {store?.role === "owner" && (
            <Button
              icon={<SettingOutlined aria-hidden="true" />}
              onClick={() => setManage(true)}
            >
              {zh ? "管理" : "Manage"}
            </Button>
          )}
          <Button icon={<LockOutlined aria-hidden="true" />} onClick={lock}>
            {zh ? "锁定" : "Lock"}
          </Button>
        </Space>
      </div>
      {notice && <Alert type="warning" title={notice} />}
      {error ? (
        <Alert type="error" title={error} />
      ) : !store ? (
        <Spin />
      ) : instance ? (
        item ? (
          <Workspace
            key={
              item.id + ":" + item.generation + ":" + (item.accessVersion ?? "")
            }
            item={item}
            api={api}
            refresh={refresh}
          />
        ) : (
          <Empty
            description={
              zh
                ? "实例不可用或授权已撤销"
                : "Instance unavailable or access revoked"
            }
          />
        )
      ) : store.instances.length ? (
        <div className={styles.grid}>
          {store.instances.map((i) => (
            <Card key={i.id} title={i.title} extra={<Tag>{i.space}</Tag>}>
              <div className={styles.line}>
                <Typography.Text strong>{i.id}</Typography.Text>
                <Typography.Text type="secondary">
                  v{i.revision}
                </Typography.Text>
              </div>
              {i.enabled ? (
                <Space wrap>
                  <Button
                    type="link"
                    disabled={Boolean(opening)}
                    loading={opening === i.id}
                    onClick={async () => {
                      setOpening(i.id);
                      setNotice("");
                      try {
                        const result = await launchBusinessApp(i, secret);
                        if (result.mode === "desktop") {
                          setNotice(
                            zh
                              ? "已在系统浏览器打开独立应用，请在浏览器内使用成员凭据或邀请码登录。"
                              : "Opened the standalone app in your browser. Sign in there with a member credential or invite code.",
                          );
                          setOpening("");
                        }
                      } catch {
                        setNotice(
                          isDesktopShell()
                            ? zh
                              ? "无法在系统浏览器打开应用，请复制业务链接手动访问。"
                              : "Could not open the app in your browser. Copy the app URL instead."
                            : zh
                              ? "请使用已授权的成员身份进入应用"
                              : "Sign in with a member credential first",
                        );
                        setOpening("");
                      }
                    }}
                  >
                    {zh ? "打开应用" : "Open app"} <ArrowRightOutlined />
                  </Button>
                  <Typography.Text
                    copyable={{
                      text: buildBusinessAppUrl(i),
                    }}
                  >
                    {zh ? "复制业务链接" : "Copy app URL"}
                  </Typography.Text>
                  <Button type="link" onClick={() => setInstance(i.id)}>
                    {zh ? "打开实例" : "Open instance"}
                  </Button>
                </Space>
              ) : (
                <Tag>{zh ? "已停用" : "Disabled"}</Tag>
              )}
            </Card>
          ))}
        </div>
      ) : (
        <Empty description={zh ? "暂无可用实例" : "No instances available"} />
      )}
      {store?.role === "owner" && (
        <Drawer
          size="min(840px, 100vw)"
          open={manage}
          destroyOnHidden
          onClose={() => setManage(false)}
          title={t("toolbox.tool.plugins.title")}
        >
          <Tabs
            destroyOnHidden
            items={[
              {
                key: "general",
                label: zh ? "插件与实例" : "Plugins & instances",
                children: (
                  <Management api={api} store={store} refresh={refresh} />
                ),
              },
              {
                key: "collections",
                label: zh ? "数据集合" : "Collections",
                children: <Collections api={api} store={store} />,
              },
            ]}
          />
        </Drawer>
      )}
    </>
  );
}
