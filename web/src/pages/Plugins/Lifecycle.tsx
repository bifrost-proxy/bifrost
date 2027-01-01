import { useRef, useState } from "react";
import {
  Alert,
  AutoComplete,
  Button,
  Card,
  Checkbox,
  Collapse,
  Input,
  Modal,
  Popconfirm,
  Space,
  Typography,
} from "antd";
import { useI18n } from "../../i18n";
import type { Api, Catalog, Fields } from "./model";
import { preview, reviewed, type Candidate } from "./release";

const reasons: Record<string, string> = {
  manual: "手动备份",
  install: "本地升级前",
  release: "签名升级前",
  uninstall: "卸载前",
  restore: "恢复前",
  rollback: "回滚前",
};
type Snapshot = {
  backup: string;
  version: string;
  reason: string;
  at: number;
  instances: number;
  can_rollback: boolean;
};
type History = {
  installed: boolean;
  plugin: string;
  version: string;
  publisher?: string;
  trusted_publisher?: string;
  digest: string;
  backups: Snapshot[];
};
type Props = { api: Api; store: Catalog; refresh: () => void };

export function InstallReview({
  candidate,
  api,
  close,
  refresh,
}: { candidate: Candidate; close: () => void } & Pick<
  Props,
  "api" | "refresh"
>) {
  const zh = useI18n().locale === "zh-CN";
  const [publisher, setPublisher] = useState("");
  const [digest, setDigest] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function submit() {
    setError("");
    setBusy(true);
    try {
      await api(reviewed(candidate, publisher, digest, confirmed));
      refresh();
      close();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal
      open
      title={zh ? "核对安装来源与权限" : "Review source and permissions"}
      onCancel={close}
      onOk={submit}
      confirmLoading={busy}
    >
      <Space orientation="vertical" style={{ width: "100%" }}>
        <Typography.Text>
          {zh
            ? "仅安装已审查的包。以下内容由包提供，尚未验证。"
            : "Only install reviewed packages. This preview is unverified."}
        </Typography.Text>
        <Typography.Paragraph>
          <pre style={{ maxHeight: "25vh", overflow: "auto" }}>
            {JSON.stringify(preview(candidate), null, 2)}
          </pre>
        </Typography.Paragraph>
        {candidate.op === "release" && (
          <label>
            {zh
              ? "从可信渠道取得的发布者公钥"
              : "Publisher key from an independent trusted channel"}
            <Input
              value={publisher}
              onChange={(e) => setPublisher(e.target.value)}
            />
          </label>
        )}
        <label>
          {zh
            ? "替换未签名包时，核对来源后输入当前摘要"
            : "To replace unsigned code, verify its source and enter the current digest"}
          <Input value={digest} onChange={(e) => setDigest(e.target.value)} />
        </label>
        <Checkbox
          checked={confirmed}
          onChange={(e) => setConfirmed(e.target.checked)}
        >
          {zh
            ? "确认权限扩张并撤销原授权"
            : "Approve expanded permissions and revoke previous grants"}
        </Checkbox>
        {error && <Alert type="error" title={error} />}
      </Space>
    </Modal>
  );
}

export default function Lifecycle({ api, store, refresh }: Props) {
  const zh = useI18n().locale === "zh-CN";
  const picker = useRef<HTMLInputElement>(null);
  const [candidate, setCandidate] = useState<Candidate>();
  const [plugin, setPlugin] = useState("");
  const [history, setHistory] = useState<History>();
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function load(command?: Fields) {
    setBusy(true);
    setError("");
    setConfirm(false);
    try {
      if (command) {
        await api({ ...command, plugin });
        refresh();
      }
      setHistory(await api<History>({ op: "history", plugin }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function importRelease(file: File) {
    setError("");
    try {
      if (file.size > 1024 * 1024) throw Error("Max 1 MiB");
      const selection: Candidate = {
        op: "release",
        artifact: JSON.parse(await file.text()),
      };
      preview(selection);
      setCandidate(selection);
    } catch {
      setError(
        zh ? "无效的签名制品，最大 1 MiB" : "Invalid release. Max 1 MiB.",
      );
    }
  }
  const versionFirst = new Set<string>();
  return (
    <>
      <input
        hidden
        type="file"
        accept=".json"
        ref={picker}
        onChange={(e) => {
          const file = e.target.files?.[0];
          if (file) void importRelease(file);
          e.target.value = "";
        }}
      />
      <Button onClick={() => picker.current?.click()}>
        {zh ? "导入签名制品" : "Import signed release"}
      </Button>
      {candidate && (
        <InstallReview
          api={api}
          candidate={candidate}
          refresh={() => {
            refresh();
            setHistory(undefined);
          }}
          close={() => setCandidate(undefined)}
        />
      )}
      {error && <Alert type="error" title={error} />}
      <Collapse
        items={[
          {
            key: "history",
            label: zh
              ? "版本、备份与凭据"
              : "Versions, backups and credentials",
            children: (
              <Space orientation="vertical" style={{ width: "100%" }}>
                <AutoComplete
                  disabled={busy}
                  value={plugin}
                  onChange={(v) => {
                    setPlugin(v);
                    setHistory(undefined);
                    setConfirm(false);
                  }}
                  placeholder={
                    zh
                      ? "插件 ID（含已卸载）"
                      : "Plugin ID, including uninstalled"
                  }
                  style={{ width: "100%" }}
                  options={store.plugins?.map((p) => ({ value: p.id }))}
                />
                <Space wrap>
                  <Button disabled={!plugin || busy} onClick={() => load()}>
                    {zh ? "查询历史" : "View history"}
                  </Button>
                  <Button
                    disabled={!plugin || busy}
                    onClick={() => load({ op: "backup" })}
                  >
                    {zh ? "立即备份" : "Back up now"}
                  </Button>
                </Space>
                {history && (
                  <>
                    <Typography.Text strong>
                      {history.plugin} · {history.version}
                      {!history.installed &&
                        (zh ? "（已卸载）" : " (uninstalled)")}
                    </Typography.Text>
                    <Typography.Text style={{ overflowWrap: "anywhere" }}>
                      {history.publisher ? (
                        <>
                          {zh ? "发布者公钥" : "Publisher key"}
                          <br />
                          {history.publisher}
                        </>
                      ) : zh ? (
                        "未签名"
                      ) : (
                        "Unsigned"
                      )}
                    </Typography.Text>
                    {history.trusted_publisher && !history.publisher && (
                      <Typography.Text style={{ overflowWrap: "anywhere" }}>
                        {zh ? "后续升级公钥" : "Pinned update key"} ·{" "}
                        {history.trusted_publisher}
                      </Typography.Text>
                    )}
                    <Typography.Text>
                      {zh ? "当前包摘要" : "Current digest"}
                    </Typography.Text>
                    <Typography.Paragraph
                      copyable
                      style={{ overflowWrap: "anywhere" }}
                    >
                      {history.digest}
                    </Typography.Paragraph>
                    {history.backups.length > 0 && (
                      <Checkbox
                        checked={confirm}
                        onChange={(e) => setConfirm(e.target.checked)}
                      >
                        {zh
                          ? "本次恢复若扩权，确认撤销原授权"
                          : "If restoring adds permissions, revoke current grants"}
                      </Checkbox>
                    )}
                    {history.backups.map((b) => {
                      const first = !versionFirst.has(b.version);
                      versionFirst.add(b.version);
                      const action = (rollback: boolean) => (
                        <Popconfirm
                          title={
                            zh
                              ? "将先备份当前状态，再替换所有实例的数据和代码。已撤销的授权不会恢复。"
                              : "Back up current state and replace all instance data and code? Revoked grants stay revoked."
                          }
                          onConfirm={() =>
                            load(
                              rollback
                                ? {
                                    op: "rollback",
                                    version: b.version,
                                    confirm_permissions: confirm,
                                  }
                                : {
                                    op: "restore",
                                    backup: b.backup,
                                    confirm_permissions: confirm,
                                  },
                            )
                          }
                        >
                          <Button disabled={busy}>
                            {rollback
                              ? zh
                                ? "回滚版本"
                                : "Roll back"
                              : zh
                                ? "恢复备份"
                                : "Restore"}
                          </Button>
                        </Popconfirm>
                      );
                      return (
                        <Card size="small" key={b.backup}>
                          <strong>
                            {b.version} ·{" "}
                            {zh ? (reasons[b.reason] ?? b.reason) : b.reason}
                          </strong>
                          <p>
                            {new Date(b.at * 1000).toLocaleString()} ·{" "}
                            {b.instances} {zh ? "个实例" : "instances"}
                          </p>
                          <Typography.Paragraph
                            style={{ overflowWrap: "anywhere" }}
                          >
                            {zh ? "备份 ID" : "Backup ID"} · {b.backup}
                          </Typography.Paragraph>
                          <Space wrap>
                            {action(false)}
                            {first && b.can_rollback && action(true)}
                          </Space>
                        </Card>
                      );
                    })}
                  </>
                )}
                <Typography.Text>
                  {zh
                    ? "凭据只在本机终端处理。轮换用 plugin credential rotate，遗失时用 plugin credential recover 并输入一次性恢复码。"
                    : "Use the local CLI for credentials. Run plugin credential rotate or enter your one-use recovery code with plugin credential recover."}
                </Typography.Text>
              </Space>
            ),
          },
        ]}
      />
    </>
  );
}
