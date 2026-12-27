import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Flex,
  Input,
  Select,
  Space,
  Switch,
  Tag,
  Typography,
} from "antd";
import { DeleteOutlined, PlusOutlined, ReloadOutlined } from "@ant-design/icons";
import {
  applyPrivateNetwork,
  loadPrivateNetwork,
  type Device,
  type PrivateNetworkGroup,
  type PrivateNetworkPolicy,
  type PrivateNetworkRule,
  type PrivateNetworkSnapshot,
} from "../../api/policy";
import { getApiErrorPayload } from "../../api/client";
import { useI18n } from "../../i18n";

const documentOf = (snapshot: PrivateNetworkSnapshot): PrivateNetworkPolicy => ({
  enabled: snapshot.enabled,
  rules: snapshot.rules,
  groups: snapshot.groups,
});

interface Props {
  devices: Device[];
}

export default function PrivateNetwork({ devices }: Props) {
  const { t } = useI18n();
  const [snapshot, setSnapshot] = useState<PrivateNetworkSnapshot>();
  const [draft, setDraft] = useState<PrivateNetworkPolicy>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [conflict, setConflict] = useState(false);
  const [portError, setPortError] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const next = await loadPrivateNetwork();
      setSnapshot(next);
      setDraft(documentOf(next));
      setConflict(false);
      setPortError(false);
    } catch (reason) {
      setError(getApiErrorPayload(reason).message);
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const options = useMemo(
    () => devices
      .filter((row) => row.managed && row.protocol === "wireguard")
      .map((row) => ({
        value: row.id,
        label: `${row.name}${row.private_ip ? ` · ${row.private_ip}` : ""}`,
        disabled: !row.enabled || row.target === "deny",
      })),
    [devices],
  );

  const editable = !!snapshot?.supported && !!snapshot.hot_update && !busy && !conflict;
  const dirty = !!snapshot && !!draft &&
    JSON.stringify(documentOf(snapshot)) !== JSON.stringify(draft);

  const save = async () => {
    if (!snapshot || !draft || !editable || !dirty || portError) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const next = await applyPrivateNetwork(snapshot.revision, draft);
      setSnapshot(next);
      setDraft(documentOf(next));
      setNotice(t("policy.privateNetwork.saved", { revision: next.revision }));
    } catch (reason) {
      const payload = getApiErrorPayload(reason);
      setError(payload.message);
      if (payload.status === 409) setConflict(true);
    } finally {
      setBusy(false);
    }
  };

  const patchRule = (index: number, change: Partial<PrivateNetworkRule>) =>
    setDraft((current) => current && ({
      ...current,
      rules: current.rules.map((row, i) => i === index ? { ...row, ...change } : row),
    }));
  const patchGroup = (index: number, change: Partial<PrivateNetworkGroup>) =>
    setDraft((current) => current && ({
      ...current,
      groups: current.groups.map((row, i) => i === index ? { ...row, ...change } : row),
    }));

  const ports = (value: number[], onChange: (next: number[]) => void, label: string) => (
    <Select
      mode="tags"
      aria-label={label}
      placeholder={label}
      value={value.map(String)}
      tokenSeparators={[",", " "]}
      disabled={!editable}
      options={[]}
      style={{ minWidth: 145, flex: "1 1 145px" }}
      onChange={(next: string[]) => {
        if (next.some((item) => !/^\d+$/.test(item) || Number(item) < 1 || Number(item) > 65535)) {
          setPortError(true);
          return;
        }
        setPortError(false);
        onChange([...new Set(next.map(Number))]);
      }}
    />
  );

  return (
    <Flex vertical gap={14} data-testid="private-network-panel">
      <Flex align="center" justify="space-between" wrap="wrap" gap={10}>
        <div>
          <Typography.Title level={5} style={{ margin: 0 }}>
            {t("policy.privateNetwork.title")}
          </Typography.Title>
          <Typography.Text type="secondary">{t("policy.privateNetwork.subtitle")}</Typography.Text>
        </div>
        <Space wrap>
          <Button icon={<ReloadOutlined />} onClick={() => void load()} loading={busy}>
            {t("policy.privateNetwork.reload")}
          </Button>
          <Button type="primary" data-testid="private-network-save" disabled={!dirty || !editable || portError} loading={busy} onClick={() => void save()}>
            {t("policy.privateNetwork.save")}
          </Button>
        </Space>
      </Flex>
      {error && <Alert type="error" showIcon message={error} />}
      {notice && <Alert type="success" showIcon message={notice} />}
      {conflict && <Alert type="warning" showIcon message={t("policy.privateNetwork.conflict")} />}
      {portError && <Alert type="warning" showIcon message={t("policy.privateNetwork.invalidPort")} />}
      {snapshot && draft && (
        <>
          <Card size="small">
            <Flex align="center" justify="space-between" wrap="wrap" gap={16}>
              <div>
                <Space wrap>
                  <Typography.Text strong>{t("policy.privateNetwork.enabled")}</Typography.Text>
                  <Tag color={snapshot.effective ? "green" : "default"}>{t(snapshot.effective ? "policy.privateNetwork.active" : "policy.privateNetwork.inactive")}</Tag>
                  <Tag>{t("policy.privateNetwork.revision", { revision: snapshot.revision })}</Tag>
                  <Tag>{t("policy.privateNetwork.defaultDeny")}</Tag>
                </Space>
                <div><Typography.Text type="secondary">{t("policy.privateNetwork.enableNote")}</Typography.Text></div>
              </div>
              <Switch aria-label={t("policy.privateNetwork.enabled")} data-testid="private-network-enable" checked={draft.enabled} disabled={!editable} onChange={(enabled) => setDraft({ ...draft, enabled })} />
            </Flex>
          </Card>
          {snapshot.ha_mode && <Alert showIcon type="info" message={t("policy.privateNetwork.haReadOnly")} />}
          {!snapshot.listener_available && <Alert showIcon type="warning" message={t("policy.privateNetwork.noListener")} />}
          {snapshot.listener_available && !snapshot.ha_mode && !snapshot.hot_update && <Alert showIcon type="warning" message={t(snapshot.initialization_required ? "policy.privateNetwork.initializeFirst" : "policy.privateNetwork.unsupported")} />}
          <Card size="small" title={t("policy.privateNetwork.groups")} extra={
            <Button disabled={!editable} icon={<PlusOutlined />} onClick={() => setDraft({ ...draft, groups: [...draft.groups, { id: "", members: [], mutual: false, tcp: [], udp: [] }] })}>{t("policy.privateNetwork.addGroup")}</Button>
          }>
            <Typography.Paragraph type="secondary">{t("policy.privateNetwork.groupNote")}</Typography.Paragraph>
            <Flex vertical gap={12}>
              {draft.groups.map((group, index) => (
                <Card size="small" key={index} data-testid="private-network-group">
                  <Flex gap={8} align="center" wrap="wrap">
                    <Input aria-label={t("policy.privateNetwork.groupId")} placeholder={t("policy.privateNetwork.groupId")} value={group.id} disabled={!editable} onChange={(event) => patchGroup(index, { id: event.target.value })} style={{ flex: "1 1 160px" }} />
                    <Switch checked={group.mutual} disabled={!editable} onChange={(mutual) => patchGroup(index, { mutual })} aria-label={t("policy.privateNetwork.mutual")} />
                    <Typography.Text>{t("policy.privateNetwork.mutual")}</Typography.Text>
                    <Button aria-label={t("policy.privateNetwork.remove")} icon={<DeleteOutlined />} danger disabled={!editable} onClick={() => setDraft({ ...draft, groups: draft.groups.filter((_, i) => i !== index) })} />
                  </Flex>
                  <Flex gap={8} wrap="wrap" style={{ marginTop: 10 }}>
                    <Select mode="multiple" options={options} value={group.members} onChange={(members) => patchGroup(index, { members })} placeholder={t("policy.privateNetwork.members")} aria-label={t("policy.privateNetwork.members")} disabled={!editable} style={{ flex: "2 1 240px" }} />
                    {ports(group.tcp, (tcp) => patchGroup(index, { tcp }), "TCP")}
                    {ports(group.udp, (udp) => patchGroup(index, { udp }), "UDP")}
                  </Flex>
                </Card>
              ))}
              {draft.groups.length === 0 && <Typography.Text type="secondary">{t("policy.privateNetwork.noGroups")}</Typography.Text>}
            </Flex>
          </Card>
          <Card size="small" title={t("policy.privateNetwork.rules")} extra={
            <Button disabled={!editable} icon={<PlusOutlined />} onClick={() => setDraft({ ...draft, rules: [...draft.rules, { from: "", to: "", tcp: [], udp: [] }] })}>{t("policy.privateNetwork.addRule")}</Button>
          }>
            <Typography.Paragraph type="secondary">{t("policy.privateNetwork.ruleNote")}</Typography.Paragraph>
            <Flex vertical gap={10}>
              {draft.rules.map((rule, index) => (
                <Flex key={index} gap={8} align="center" wrap="wrap" data-testid="private-network-rule">
                  <Select options={options} value={rule.from || undefined} onChange={(from) => patchRule(index, { from })} placeholder={t("policy.privateNetwork.from")} aria-label={t("policy.privateNetwork.from")} disabled={!editable} style={{ flex: "1 1 170px" }} />
                  <Typography.Text aria-hidden>→</Typography.Text>
                  <Select options={options} value={rule.to || undefined} onChange={(to) => patchRule(index, { to })} placeholder={t("policy.privateNetwork.to")} aria-label={t("policy.privateNetwork.to")} disabled={!editable} style={{ flex: "1 1 170px" }} />
                  {ports(rule.tcp, (tcp) => patchRule(index, { tcp }), "TCP")}
                  {ports(rule.udp, (udp) => patchRule(index, { udp }), "UDP")}
                  <Button aria-label={t("policy.privateNetwork.remove")} icon={<DeleteOutlined />} danger disabled={!editable} onClick={() => setDraft({ ...draft, rules: draft.rules.filter((_, i) => i !== index) })} />
                </Flex>
              ))}
              {draft.rules.length === 0 && <Typography.Text type="secondary">{t("policy.privateNetwork.noRules")}</Typography.Text>}
            </Flex>
          </Card>
        </>
      )}
    </Flex>
  );
}
