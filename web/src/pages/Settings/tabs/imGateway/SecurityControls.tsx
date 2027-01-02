import { useState } from "react";
import {
  Alert,
  Button,
  Empty,
  Input,
  Modal,
  Radio,
  Select,
  Tag,
  Typography,
} from "antd";
import {
  projectName,
  type PendingAction,
  type PermissionMode,
  type SecurityChange,
  type SecuritySnapshot,
} from "../../../../api/managerSecurity";
import { useI18n } from "../../../../i18n";
import styles from "./ManagerSecurity.module.css";

export interface AccessProps {
  snapshot: SecuritySnapshot;
  now: number;
  busy: boolean;
  commit: (change: SecurityChange) => void;
}

function Deadline({ at, now }: { at: number; now: number }) {
  const { locale, t } = useI18n();
  const seconds = Math.max(0, Math.ceil((at - now) / 1000));
  const time =
    Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");
  return (
    <div className={styles.row}>
      <time dateTime={new Date(at).toISOString()}>
        {new Date(at).toLocaleString(locale)}
      </time>
      <Tag color={seconds <= 60 ? "warning" : "processing"}>
        {seconds
          ? t("imGateway.manager.security.remaining", { time })
          : t("imGateway.manager.security.expired")}
      </Tag>
    </div>
  );
}

function Identity({ s }: { s: SecuritySnapshot }) {
  const { t } = useI18n();
  return (
    <>
      <dt>{t("imGateway.manager.security.provider")}</dt>
      <dd>{s.providerId}</dd>
      {s.owner && (
        <>
          <dt>{t("imGateway.manager.security.owner")}</dt>
          <dd>{s.owner}</dd>
        </>
      )}
    </>
  );
}

export function Effective({ snapshot: s, now, busy, commit }: AccessProps) {
  const { t } = useI18n();
  const [revoking, setRevoking] = useState(false);
  const [pair, setPair] = useState<string>();
  const live = s.expiresAt !== null && s.expiresAt > now;
  const canBind = live && s.pairing && s.pairing.expiresAt > now && !busy;

  return (
    <section className={styles.box}>
      <div className={styles.row}>
        <Typography.Text strong>
          {t(
            s.expiresAt !== null && s.expiresAt <= now
              ? "imGateway.manager.security.previous"
              : "imGateway.manager.security.current",
          )}
        </Typography.Text>
        <Tag color={s.mode === "application" ? "default" : "warning"}>
          {t(`imGateway.manager.security.${s.mode}`)}
        </Tag>
        {(s.mode !== "application" || s.pending.length > 0) && (
          <Button
            danger
            disabled={busy}
            style={{ marginInlineStart: "auto" }}
            onClick={() => setRevoking(true)}
          >
            {t("imGateway.manager.security.revoke")}
          </Button>
        )}
      </div>
      <dl className={styles.details}>
        <dt>{t("imGateway.manager.security.provider")}</dt>
        <dd>
          <bdi>
            {s.channel} · {s.providerId}
          </bdi>
        </dd>
        <dt>{t("imGateway.manager.security.identity")}</dt>
        <dd>
          <bdi>{s.owner ?? "—"}</bdi>
        </dd>
        <dt>{t("imGateway.manager.security.authority")}</dt>
        <dd>
          {s.effective && live ? (
            <Tag color="success">
              {s.verified
                ? "Owner · L0–L4"
                : t("imGateway.manager.security.development")}
            </Tag>
          ) : (
            t("imGateway.manager.security.inactive")
          )}
        </dd>
        {s.project && (
          <>
            <dt>{t("imGateway.manager.security.project")}</dt>
            <dd>{s.project}</dd>
          </>
        )}
        {s.expiresAt !== null && (
          <>
            <dt>{t("imGateway.manager.security.expiry")}</dt>
            <dd>
              <Deadline at={s.expiresAt} now={now} />
            </dd>
          </>
        )}
        <dt>{t("imGateway.manager.security.sandbox")}</dt>
        <dd>
          <strong>{s.sandbox.engine}</strong>
          <br />
          {s.sandbox.detail}
        </dd>
      </dl>
      {s.mode === "management" && s.owner && live && (
        <Alert
          type={s.verified ? "success" : "warning"}
          showIcon
          title={t(
            s.verified
              ? "imGateway.manager.security.ownerCommand"
              : "imGateway.manager.security.pairHint",
          )}
          description={
            s.pairing && (
              <div className={styles.row}>
                <Deadline at={s.pairing.expiresAt} now={now} />
                <Button
                  danger
                  disabled={!canBind}
                  data-testid="bind-owner"
                  onClick={() => setPair(s.pairing?.id)}
                >
                  {t("imGateway.manager.security.bind")}
                </Button>
              </div>
            )
          }
        />
      )}
      <Modal
        centered
        open={!!pair && pair === s.pairing?.id}
        onCancel={() => setPair(undefined)}
        title={t("imGateway.manager.security.bind")}
        okText={t("imGateway.manager.security.confirm")}
        okButtonProps={{ danger: true, disabled: !canBind }}
        cancelButtonProps={{ autoFocus: true }}
        onOk={() => {
          if (pair && pair === s.pairing?.id && canBind)
            commit({ op: "bind", id: pair });
          setPair(undefined);
        }}
      >
        <dl className={styles.details}>
          <Identity s={s} />
        </dl>
        <p>{t("imGateway.manager.security.managementHint")}</p>
      </Modal>
      {!s.owner && (
        <Alert
          showIcon
          type="warning"
          title={t("imGateway.manager.security.missing")}
        />
      )}
      {s.sandbox.available ? (
        <div>
          <Tag color="success">{t("imGateway.manager.security.available")}</Tag>
        </div>
      ) : (
        <Alert
          showIcon
          type="warning"
          title={t("imGateway.manager.security.unsupported")}
        />
      )}
      <Modal
        centered
        open={revoking}
        title={t("imGateway.manager.security.revoke")}
        okText={t("imGateway.manager.security.revoke")}
        cancelText={t("imGateway.manager.security.cancel")}
        okButtonProps={{ danger: true, disabled: busy }}
        cancelButtonProps={{ autoFocus: true }}
        onCancel={() => setRevoking(false)}
        onOk={() => {
          setRevoking(false);
          commit({ op: "revoke" });
        }}
      >
        <dl className={styles.details}>
          <Identity s={s} />
        </dl>
        <p>{t("imGateway.manager.security.revokeHint")}</p>
      </Modal>
    </section>
  );
}

const modes: PermissionMode[] = ["application", "development", "management"];
export function Access({ snapshot: s, busy, commit }: AccessProps) {
  const { t } = useI18n();
  const [mode, choose] = useState<PermissionMode>(s.mode);
  const [minutes, setMinutes] = useState(15);
  const [project, setProject] = useState(s.project ?? "");
  const [review, setReview] = useState(false);
  const disabled = (m: PermissionMode) =>
    m !== "application" &&
    (!s.owner || (m === "development" && !s.sandbox.available));
  const invalid = mode === "development" && !projectName.test(project);
  const blocked =
    busy ||
    disabled(mode) ||
    invalid ||
    (mode === "application" && s.mode === mode && !s.pending.length);
  function submit() {
    if (blocked) return;
    setReview(false);
    const ttlSeconds = minutes * 60;
    switch (mode) {
      case "application":
        return commit({ op: "configure", mode });
      case "development":
        return commit({ op: "configure", mode, project, ttlSeconds });
      case "management":
        return commit({ op: "configure", mode, ttlSeconds });
    }
  }
  return (
    <div className={styles.stack}>
      <Radio.Group
        aria-label={t("imGateway.manager.security.scope")}
        className={styles.stack}
        value={mode}
        disabled={busy}
        onChange={(e) => choose(e.target.value)}
      >
        {modes.map((m) => (
          <Radio
            className={styles.radio}
            key={m}
            value={m}
            disabled={busy || disabled(m)}
          >
            <strong>{t(`imGateway.manager.security.${m}`)}</strong>
            <small>{t(`imGateway.manager.security.${m}Hint`)}</small>
          </Radio>
        ))}
      </Radio.Group>
      {mode === "development" && (
        <label>
          {t("imGateway.manager.security.project")}
          <Input
            value={project}
            disabled={busy || disabled(mode)}
            autoComplete="off"
            placeholder="reading"
            maxLength={48}
            status={invalid && project ? "error" : undefined}
            onChange={(e) => setProject(e.target.value)}
          />
          <Typography.Text type={invalid && project ? "danger" : "secondary"}>
            {t("imGateway.manager.security.projectHint")}
          </Typography.Text>
        </label>
      )}
      {mode !== "application" && (
        <div className={styles.row}>
          {t("imGateway.manager.security.duration")}
          <Select
            aria-label={t("imGateway.manager.security.duration")}
            value={minutes}
            onChange={setMinutes}
            disabled={busy || disabled(mode)}
            options={[1, 5, 15, 30, 60].map((n) => ({
              value: n,
              label: t("imGateway.manager.security.minutes", { n }),
            }))}
          />
        </div>
      )}
      <Button type="primary" disabled={blocked} onClick={() => setReview(true)}>
        {t("imGateway.manager.security.save")}
      </Button>
      <Modal
        centered
        title={t("imGateway.manager.security.save")}
        open={review}
        onCancel={() => setReview(false)}
        onOk={submit}
        okText={t("imGateway.manager.security.confirm")}
        cancelText={t("imGateway.manager.security.cancel")}
        okButtonProps={{ disabled: blocked, danger: mode === "management" }}
        cancelButtonProps={{ autoFocus: true }}
      >
        <div className={styles.stack}>
          <dl className={styles.details}>
            <Identity s={s} />
            <dt>{t("imGateway.manager.security.scope")}</dt>
            <dd>{t(`imGateway.manager.security.${mode}`)}</dd>
            {mode === "development" && (
              <>
                <dt>{t("imGateway.manager.security.project")}</dt>
                <dd>{project}</dd>
              </>
            )}
            {mode !== "application" && (
              <>
                <dt>{t("imGateway.manager.security.duration")}</dt>
                <dd>
                  {t("imGateway.manager.security.minutes", { n: minutes })}
                </dd>
              </>
            )}
          </dl>
          {t(`imGateway.manager.security.${mode}Hint`)}
          <Alert
            type="warning"
            showIcon
            title={t("imGateway.manager.security.replace")}
          />
        </div>
      </Modal>
    </div>
  );
}

function RequestDetails({
  entry: p,
  now,
}: {
  entry: PendingAction;
  now: number;
}) {
  const { t } = useI18n();
  return (
    <dl className={styles.details}>
      <dt>{t("imGateway.manager.security.subject")}</dt>
      <dd>{p.subject}</dd>
      <dt>{t("imGateway.manager.security.operation")}</dt>
      <dd>
        {p.action === "stop_task"
          ? t("imGateway.manager.security.stop_task")
          : p.action}
      </dd>
      <dt>{t("imGateway.manager.security.resource")}</dt>
      <dd>{p.resource}</dd>
      <dt>{t("imGateway.manager.security.parameters")}</dt>
      <dd>{p.parameters}</dd>
      <dt>{t("imGateway.manager.security.risk")}</dt>
      <dd>{p.risk}</dd>
      <dt>{t("imGateway.manager.security.expiry")}</dt>
      <dd>
        <Deadline at={p.expiresAt} now={now} />
      </dd>
    </dl>
  );
}

export function ApprovalQueue({ snapshot: s, now, busy, commit }: AccessProps) {
  const { t } = useI18n();
  const [choice, select] = useState<{ id: string; op: "approve" | "reject" }>();
  const selected = s.pending.find((p) => p.id === choice?.id);
  const active = (p: PendingAction) =>
    s.owner &&
    s.mode === "management" &&
    s.expiresAt !== null &&
    now < s.expiresAt &&
    now < p.expiresAt;
  const recognized = (p: PendingAction) =>
    p.action === "stop_task" && p.parameters === "taskId=" + p.resource;
  const approve = choice?.op === "approve";
  const blocked =
    busy ||
    !selected ||
    !active(selected) ||
    (approve && !recognized(selected));
  const title = t(
    approve
      ? "imGateway.manager.security.approve"
      : "imGateway.manager.security.reject",
  );
  return (
    <div className={styles.stack}>
      <Typography.Text type="secondary">
        {t("imGateway.manager.security.pendingHint")}
      </Typography.Text>
      {s.pending.length === 0 && (
        <Empty
          image={Empty.PRESENTED_IMAGE_SIMPLE}
          description={t("imGateway.manager.security.noPending")}
        />
      )}
      {s.pending.map((p) => (
        <section className={styles.box} key={p.id}>
          <RequestDetails entry={p} now={now} />
          {(!active(p) || !recognized(p)) && (
            <Alert
              type="warning"
              showIcon
              title={t("imGateway.manager.security.mismatch")}
            />
          )}
          <div className={styles.row}>
            <Button
              disabled={busy || !active(p)}
              onClick={() => select({ id: p.id, op: "reject" })}
            >
              {t("imGateway.manager.security.reject")}
            </Button>
            <Button
              danger
              type="primary"
              disabled={busy || !active(p) || !recognized(p)}
              onClick={() => select({ id: p.id, op: "approve" })}
            >
              {t("imGateway.manager.security.approve")}
            </Button>
          </div>
        </section>
      ))}
      {selected && choice && (
        <Modal
          centered
          open
          title={title}
          okText={title}
          cancelText={t("imGateway.manager.security.cancel")}
          okButtonProps={{ danger: approve, disabled: blocked }}
          cancelButtonProps={{ autoFocus: true }}
          onCancel={() => select(undefined)}
          onOk={() => {
            if (!blocked) {
              select(undefined);
              commit(choice);
            }
          }}
        >
          <div className={styles.stack}>
            <dl className={styles.details}>
              <Identity s={s} />
            </dl>
            <RequestDetails entry={selected} now={now} />
            {approve && (
              <Alert
                showIcon
                type="warning"
                title={t("imGateway.manager.security.warning")}
              />
            )}
          </div>
        </Modal>
      )}
    </div>
  );
}

const labels = [
  "bind",
  "configure",
  "revoke",
  "stop_task",
  "develop",
  "expire",
  "application",
  "development",
  "management",
  "pending",
  "approved",
  "rejected",
  "revoked",
  "expired",
  "denied",
  "success",
] as const;
export function Audit({ snapshot: s }: Pick<AccessProps, "snapshot">) {
  const { locale, t } = useI18n();
  function label(value: string) {
    if (value === "failed") return t("imGateway.manager.security.failure");
    const known = labels.find((key) => key === value);
    return known ? t(`imGateway.manager.security.${known}`) : value;
  }
  return (
    <div className={styles.stack}>
      <Typography.Text type="secondary">
        {t("imGateway.manager.security.auditHint")}
      </Typography.Text>
      {!s.audit.length ? (
        <Empty
          image={Empty.PRESENTED_IMAGE_SIMPLE}
          description={t("imGateway.manager.security.emptyAudit")}
        />
      ) : (
        <ol className={styles.audit}>
          {s.audit.slice(0, 50).map((a, i) => (
            <li key={i}>
              <div className={styles.row}>
                <strong>{label(a.action)}</strong>
                <Tag
                  color={
                    ["failed", "denied", "rejected"].includes(a.outcome)
                      ? "warning"
                      : "default"
                  }
                >
                  {label(a.outcome)}
                </Tag>
                <time dateTime={new Date(a.at).toISOString()}>
                  {new Date(a.at).toLocaleString(locale)}
                </time>
              </div>
              <div>
                <bdi>{a.subject}</bdi>
                {a.resource && (
                  <>
                    {" "}
                    · <bdi>{a.resource}</bdi>
                  </>
                )}
              </div>
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
