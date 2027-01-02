import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import {
  Alert,
  Button,
  Drawer,
  Empty,
  Select,
  Spin,
  Tabs,
  theme,
  Typography,
} from "antd";
import { ReloadOutlined, SafetyCertificateOutlined } from "@ant-design/icons";
import { getApiErrorPayload } from "../../../../api/client";
import type { ManagerWorkspaceInfo } from "../../../../api/imGateway";
import {
  changeSecurity,
  readSecurity,
  type SecurityChange,
  type SecuritySnapshot,
} from "../../../../api/managerSecurity";
import { useI18n } from "../../../../i18n";
import {
  Access,
  ApprovalQueue,
  Audit,
  Effective,
  type AccessProps,
} from "./SecurityControls";
import styles from "./ManagerSecurity.module.css";

export default function ManagerSecurity({
  workspaces,
  preferred,
}: {
  workspaces: ManagerWorkspaceInfo[];
  preferred?: string;
}) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const [selected, select] = useState<string>();
  const provider = workspaces.find((w) => w.providerId === selected);
  const title = t("imGateway.manager.security.title");
  return (
    <>
      <Button
        size="small"
        icon={<SafetyCertificateOutlined />}
        data-testid="manager-security"
        onClick={() => {
          select(preferred ?? workspaces[0]?.providerId);
          setOpen(true);
        }}
      >
        {title}
      </Button>
      <Drawer
        title={title}
        open={open}
        size={620}
        destroyOnHidden
        onClose={() => setOpen(false)}
        styles={{ body: { padding: "clamp(12px,4vw,24px)" } }}
      >
        {open && (
          <div className={styles.stack}>
            <Typography.Text type="secondary">
              {t("imGateway.manager.security.local")}
            </Typography.Text>
            {workspaces.length === 0 ? (
              <Empty description={t("imGateway.manager.security.noProvider")} />
            ) : (
              <>
                <Select
                  aria-label={t("imGateway.manager.security.provider")}
                  value={provider?.providerId}
                  placeholder={t("imGateway.manager.security.provider")}
                  onChange={select}
                  options={workspaces.map((w) => ({
                    value: w.providerId,
                    label:
                      w.displayName && w.displayName !== w.providerId
                        ? w.displayName + " · " + w.providerId
                        : w.providerId,
                  }))}
                />
                {provider && (
                  <ProviderSecurity
                    key={provider.providerId}
                    providerId={provider.providerId}
                  />
                )}
              </>
            )}
          </div>
        )}
      </Drawer>
    </>
  );
}

// Remount per provider. Never populate a newly selected provider from a stale response.
function ProviderSecurity({ providerId }: { providerId: string }) {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const [state, setState] = useState<{
    snapshot: SecuritySnapshot;
    offset: number;
  }>();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<
    "forbidden" | "failed" | "conflict" | "updated" | "changed"
  >();
  const [tab, setTab] = useState("scope");
  const request = useRef<AbortController | null>(null);
  const polling = useRef(false);
  const version = useRef<string | undefined>(undefined);
  const load = useCallback(
    async (
      write?: { snapshot: SecuritySnapshot; change: SecurityChange },
      silent = false,
    ) => {
      // A background poll must not swallow a confirmed action.
      if (request.current) {
        if (!polling.current || silent) return;
        request.current.abort();
      }
      polling.current = silent;
      const controller = new AbortController();
      request.current = controller;
      if (!silent) {
        setBusy(true);
        setNotice(undefined);
      }
      try {
        if (write) await changeSecurity(write.snapshot, write.change);
        if (controller.signal.aborted) return;
        const start = Date.now();
        const snapshot = await readSecurity(providerId, controller.signal);
        if (controller.signal.aborted) return;
        if (write) setNotice("updated");
        else if (version.current && version.current !== snapshot.version)
          setNotice("changed");
        version.current = snapshot.version;
        setState({ snapshot, offset: snapshot.serverTime - start });
      } catch (error) {
        if (controller.signal.aborted) return;
        setState(undefined);
        version.current = undefined;
        const { status } = getApiErrorPayload(error);
        setNotice(
          status === 401 || status === 403
            ? "forbidden"
            : status === 409
              ? "conflict"
              : "failed",
        );
      } finally {
        if (request.current === controller) {
          request.current = null;
          setBusy(false);
        }
      }
    },
    [providerId],
  );
  useEffect(() => {
    void load();
    const refresh = () => {
      if (!document.hidden && version.current) void load(undefined, true);
    };
    const timer = window.setInterval(refresh, 30000);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
      request.current?.abort();
      request.current = null;
    };
  }, [load]);
  const vars = {
    "--security-line": token.colorBorderSecondary,
    "--security-muted": token.colorTextSecondary,
    "--security-selected": token.colorPrimaryBg,
    "--security-accent": token.colorPrimary,
  } as CSSProperties;
  return (
    <div style={vars} className={styles.stack}>
      <div className={styles.row}>
        <Typography.Text strong style={{ flex: 1 }}>
          {providerId}
        </Typography.Text>
        <Button
          size="small"
          icon={<ReloadOutlined />}
          loading={busy}
          onClick={() => void load()}
        >
          {t("imGateway.manager.security.refresh")}
        </Button>
      </div>
      {notice && (
        <Alert
          type={
            notice === "updated"
              ? "success"
              : notice === "changed"
                ? "warning"
                : "error"
          }
          showIcon
          title={t(`imGateway.manager.security.${notice}`)}
        />
      )}
      {!state ? (
        busy && <Spin />
      ) : (
        <Snapshot
          key={state.snapshot.version}
          {...state}
          tab={tab}
          setTab={setTab}
          busy={busy}
          commit={(change) => void load({ snapshot: state.snapshot, change })}
        />
      )}
    </div>
  );
}

function Snapshot({
  snapshot,
  offset,
  busy,
  commit,
  tab,
  setTab,
}: Omit<AccessProps, "now"> & {
  offset: number;
  tab: string;
  setTab: (v: string) => void;
}) {
  const { t } = useI18n();
  const [clock, tick] = useState(() => Date.now());
  useEffect(() => {
    if (!snapshot.expiresAt && !snapshot.pending.length) return;
    const timer = window.setInterval(() => tick(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [snapshot.expiresAt, snapshot.pending.length]);
  const props = {
    snapshot,
    now: Math.max(snapshot.serverTime, clock + offset),
    busy,
    commit,
  };
  return (
    <>
      <Effective {...props} />
      <Tabs
        activeKey={tab}
        onChange={setTab}
        destroyOnHidden
        tabBarGutter={18}
        items={[
          {
            key: "scope",
            label: t("imGateway.manager.security.scope"),
            children: <Access {...props} />,
          },
          {
            key: "pending",
            label:
              t("imGateway.manager.security.pending") +
              " (" +
              snapshot.pending.length +
              ")",
            children: <ApprovalQueue {...props} />,
          },
          {
            key: "audit",
            label: t("imGateway.manager.security.audit"),
            children: <Audit snapshot={snapshot} />,
          },
        ]}
      />
    </>
  );
}
