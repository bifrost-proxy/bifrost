import { useEffect, useRef, useState } from "react";
import { Button, Card, Checkbox, Input, Space, Typography, theme } from "antd";
import { CloudUploadOutlined } from "@ant-design/icons";
import { isAxiosError } from "axios";
import { post } from "../../api/client";
import { useI18n } from "../../i18n";
import {
  defaults,
  profileName,
  readProfile,
  type ManagerState,
  type Notice,
} from "./model";

type Props = {
  system: boolean;
  busy: boolean;
  running: boolean;
  run: (work: () => Promise<void>) => Promise<void>;
  refresh: (preferred: string) => Promise<void>;
  setNotice: (notice: Notice | undefined) => void;
};

export default function ProfileImport({
  busy,
  system,
  running,
  run,
  refresh,
  setNotice,
}: Props) {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const [pending, setPending] = useState<File>();
  const [name, setName] = useState("");
  const [immediate, setImmediate] = useState(false);
  const [drag, setDrag] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (running) setImmediate(false);
  }, [running]);
  function importFile(file: File, localName: string) {
    setPending(file);
    setName(localName);
    if (!/^[a-zA-Z0-9_-]{1,64}$/.test(localName)) {
      setNotice({ type: "error", message: t("vpnClient.badName") });
      return;
    }
    void run(async () => {
      try {
        await post("/vpn-client", {
          action: "import",
          system,
          name: localName,
          content: await readProfile(file),
        });
      } catch (error) {
        setNotice({
          type: "error",
          message: t(
            isAxiosError(error) && error.response?.status === 409
              ? "vpnClient.duplicate"
              : "vpnClient.incompatible",
          ),
        });
        return;
      }
      setPending(undefined);
      setImmediate(false);
      setNotice({
        type: "success",
        message: t("vpnClient.imported", { name: localName }),
      });
      if (immediate && !running) {
        try {
          const next = await post<ManagerState>("/vpn-client", {
            action: "state",
          });
          const imported = next.profiles.find((p) => p.name === localName);
          if (imported && !next.running && next.system === system)
            await post("/vpn-client", {
              action: "connect",
              system,
              settings: defaults(imported),
            });
        } catch {
          setNotice({ type: "error", message: t("vpnClient.partial") });
        }
      }
      await refresh(localName);
    });
  }
  function choose(files: FileList | null) {
    if (busy || !files?.length) return;
    const file = files[0];
    if (
      files.length !== 1 ||
      !/\.(bpf|json)$/i.test(file.name) ||
      file.size === 0 ||
      file.size > 1048576
    ) {
      setPending(undefined);
      setNotice({ type: "error", message: t("vpnClient.badFile") });
      return;
    }
    importFile(file, profileName(file.name));
  }
  return (
    <Card title={t("vpnClient.import")} size="small">
      <input
        hidden
        ref={picker}
        type="file"
        data-testid="vpn-file"
        accept=".bpf,.json"
        disabled={busy}
        onChange={(e) => {
          choose(e.target.files);
          e.target.value = "";
        }}
      />
      <button
        type="button"
        data-testid="vpn-drop"
        disabled={busy}
        onClick={() => picker.current?.click()}
        onDragOver={(e) => {
          e.preventDefault();
          setDrag(true);
        }}
        onDragLeave={() => setDrag(false)}
        onDrop={(e) => {
          e.preventDefault();
          setDrag(false);
          choose(e.dataTransfer.files);
        }}
        style={{
          width: "100%",
          padding: "22px 14px",
          border:
            "1px dashed " + (drag ? token.colorPrimary : token.colorBorder),
          borderRadius: token.borderRadiusLG,
          background: drag ? token.colorPrimaryBg : token.colorFillAlter,
          color: token.colorText,
          cursor: busy ? "wait" : "pointer",
          font: "inherit",
          marginBottom: 12,
        }}
      >
        <CloudUploadOutlined
          style={{ fontSize: 32, color: token.colorPrimary }}
        />
        <br />
        <Typography.Text strong>{t("vpnClient.drop")}</Typography.Text>
        <br />
        <Typography.Text type="secondary">
          {t("vpnClient.format")}
        </Typography.Text>
      </button>
      <Checkbox
        disabled={running || busy}
        checked={immediate}
        onChange={(e) => setImmediate(e.target.checked)}
      >
        {t("vpnClient.pending")}
      </Checkbox>
      {pending && !busy && (
        <Space direction="vertical" style={{ width: "100%", marginTop: 12 }}>
          <Typography.Text>{pending.name}</Typography.Text>
          <Input
            value={name}
            aria-label={t("vpnClient.name")}
            data-testid="vpn-name"
            maxLength={64}
            onChange={(e) => setName(e.target.value)}
          />
          <Space>
            <Button
              type="primary"
              data-testid="vpn-retry"
              onClick={() => importFile(pending, name)}
            >
              {t("vpnClient.import")}
            </Button>
            <Button
              onClick={() => {
                setPending(undefined);
                setNotice(undefined);
              }}
            >
              {t("vpnClient.cancel")}
            </Button>
          </Space>
        </Space>
      )}
    </Card>
  );
}
