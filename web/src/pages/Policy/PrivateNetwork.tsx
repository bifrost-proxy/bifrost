import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Flex,
  Input,
  Radio,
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
  devices as loadDevices,
  type Device,
  type PrivateNetworkGroup,
  type PrivateNetworkPolicy,
  type PrivateNetworkRule,
  type PrivateNetworkSnapshot,
} from "../../api/policy";
import { getApiErrorPayload } from "../../api/client";
import { useI18n } from "../../i18n";

// Preserve port edits while previewing both modes. Send exactly one mode.
function grantOf<T extends PrivateNetworkRule | PrivateNetworkGroup>(row: T) {
  if (row.full) return { ...row, tcp: [], udp: [] };
  const grant = { ...row };
  delete grant.full;
  return grant;
}

const documentOf = (snapshot: PrivateNetworkSnapshot): PrivateNetworkPolicy => ({
  enabled: snapshot.enabled,
  rules: snapshot.rules,
  groups: snapshot.groups,
});

export default function PrivateNetwork() {
  const { t } = useI18n();
  const [snapshot, setSnapshot] = useState<PrivateNetworkSnapshot>();
  const [draft, setDraft] = useState<PrivateNetworkPolicy>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [conflict, setConflict] = useState(false);
  const [portError, setPortError] = useState(false);
  const [devices, setDevices] = useState<Device[]>([]);
  const [deviceError, setDeviceError] = useState("");
  const [choicesReady, setChoicesReady] = useState(false);
  const [policyReady, setPolicyReady] = useState(false);
  const request = useRef(0);

  const load = useCallback(async () => {
    const generation = ++request.current;
    setBusy(true);
    setError("");
    setDeviceError("");
    setNotice("");
    setChoicesReady(false);
    setPolicyReady(false);
    const [policy, accounts] = await Promise.allSettled([loadPrivateNetwork(), loadDevices()]);
    if (generation !== request.current) return;
    if (policy.status === "fulfilled") {
      setSnapshot(policy.value);
      setDraft(documentOf(policy.value));
      setConflict(false);
      setPortError(false);
      setPolicyReady(true);
    } else {
      setError(getApiErrorPayload(policy.reason).message);
    }
    if (accounts.status === "fulfilled") {
      setDevices(accounts.value.rows);
      setChoicesReady(true);
    } else {
      setDevices([]);
      setDeviceError(getApiErrorPayload(accounts.reason).message);
    }
    setBusy(false);
  }, []);

  useEffect(() => {
    void load();
    return () => { request.current++; };
  }, [load]);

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

  const editable = policyReady && !!snapshot?.supported && !!snapshot.hot_update && !busy && !conflict;
  const dirty = !!snapshot && !!draft &&
    JSON.stringify(documentOf(snapshot)) !== JSON.stringify(draft);

  const grantEditable = editable && choicesReady;
  const disableOnly = !!snapshot?.enabled && draft?.enabled === false &&
    JSON.stringify(snapshot.rules) === JSON.stringify(draft.rules) &&
    JSON.stringify(snapshot.groups) === JSON.stringify(draft.groups);
  const canSave = editable && dirty && !portError && (choicesReady || disableOnly);

  const save = async () => {
    if (!snapshot || !draft || !canSave) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const next = await applyPrivateNetwork(snapshot.revision, {
        enabled: draft.enabled,
        rules: draft.rules.map(grantOf),
        groups: draft.groups.map(grantOf),
      });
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

  const mode = (full: boolean | undefined, change: (value: boolean) => void) => (
    <Radio.Group
      size="small"
      optionType="button"
      buttonStyle="solid"
      disabled={!grantEditable}
      value={!!full}
      onChange={(event) => change(event.target.value)}
      aria-label={t("policy.privateNetwork.mode")}
      options={[
        { value: false, label: t("policy.privateNetwork.ports") },
        { value: true, label: t("policy.privateNetwork.full") },
      ]}
    />
  );

  const ports = (value: number[], onChange: (next: number[]) => void, label: string) => (
    <Select
      mode="tags"
      aria-label={label}
      placeholder={label}
      value={value.map(String)}
      tokenSeparators={[",", " "]}
      disabled={!grantEditable}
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
          <Button type="primary" data-testid="private-network-save" disabled={!canSave} loading={busy} onClick={() => void save()}>
            {t("policy.privateNetwork.save")}
          </Button>
        </Space>
      </Flex>
      {error && <Alert type="error" showIcon message={error} />}
      {deviceError && <Alert type="warning" showIcon message={t("policy.privateNetwork.devicesUnavailable")} description={deviceError} />}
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
              <Switch aria-label={t("policy.privateNetwork.enabled")} data-testid="private-network-enable" checked={draft.enabled} disabled={!editable || (!choicesReady && !snapshot.enabled)} onChange={(enabled) => setDraft({ ...draft, enabled })} />
            </Flex>
          </Card>
          {snapshot.ha_mode && <Alert showIcon type="info" message={t("policy.privateNetwork.haReadOnly")} />}
          {!snapshot.listener_available && <Alert showIcon type="warning" message={t("policy.privateNetwork.noListener")} />}
          {snapshot.listener_available && !snapshot.ha_mode && !snapshot.hot_update && <Alert showIcon type="warning" message={t(snapshot.initialization_required ? "policy.privateNetwork.initializeFirst" : "policy.privateNetwork.unsupported")} />}
          {(draft.rules.some((r) => r.full) || draft.groups.some((g) => g.full)) && (
            <Alert type="warning" showIcon message={t("policy.privateNetwork.fullWarning")} />
          )}
          <Card size="small" title={t("policy.privateNetwork.groups")} extra={
            <Button disabled={!grantEditable} icon={<PlusOutlined />} onClick={() => setDraft({ ...draft, groups: [...draft.groups, { id: "", members: [], mutual: false, tcp: [], udp: [] }] })}>{t("policy.privateNetwork.addGroup")}</Button>
          }>
            <Typography.Paragraph type="secondary">{t("policy.privateNetwork.groupNote")}</Typography.Paragraph>
            <Flex vertical gap={12}>
              {draft.groups.map((group, index) => (
                <Card size="small" key={index} data-testid="private-network-group">
                  <Flex gap={8} align="center" wrap="wrap">
                    <Input aria-label={t("policy.privateNetwork.groupId")} placeholder={t("policy.privateNetwork.groupId")} value={group.id} disabled={!grantEditable} onChange={(event) => patchGroup(index, { id: event.target.value })} style={{ flex: "1 1 160px" }} />
                    <Switch checked={group.mutual} disabled={!grantEditable} onChange={(mutual) => patchGroup(index, { mutual, full: mutual && group.full })} aria-label={t("policy.privateNetwork.mutual")} />
                    <Typography.Text>{t("policy.privateNetwork.mutual")}</Typography.Text>
                    <Button aria-label={t("policy.privateNetwork.remove")} icon={<DeleteOutlined />} danger disabled={!grantEditable} onClick={() => setDraft({ ...draft, groups: draft.groups.filter((_, i) => i !== index) })} />
                  </Flex>
                  <Flex gap={8} wrap="wrap" style={{ marginTop: 10 }}>
                    <Select mode="multiple" options={options} value={group.members} onChange={(members) => patchGroup(index, { members })} placeholder={t("policy.privateNetwork.members")} aria-label={t("policy.privateNetwork.members")} disabled={!grantEditable} style={{ flex: "2 1 240px" }} />
                    {group.mutual && mode(group.full, (full) => patchGroup(index, { full }))}
                    {!group.full && ports(group.tcp, (tcp) => patchGroup(index, { tcp }), "TCP")}
                    {!group.full && ports(group.udp, (udp) => patchGroup(index, { udp }), "UDP")}
                  </Flex>
                </Card>
              ))}
              {draft.groups.length === 0 && <Typography.Text type="secondary">{t("policy.privateNetwork.noGroups")}</Typography.Text>}
            </Flex>
          </Card>
          <Card size="small" title={t("policy.privateNetwork.rules")} extra={
            <Button disabled={!grantEditable} icon={<PlusOutlined />} onClick={() => setDraft({ ...draft, rules: [...draft.rules, { from: "", to: "", tcp: [], udp: [] }] })}>{t("policy.privateNetwork.addRule")}</Button>
          }>
            <Typography.Paragraph type="secondary">{t("policy.privateNetwork.ruleNote")}</Typography.Paragraph>
            <Flex vertical gap={10}>
              {draft.rules.map((rule, index) => (
                <Flex key={index} gap={8} align="center" wrap="wrap" data-testid="private-network-rule">
                  <Select options={options} value={rule.from || undefined} onChange={(from) => patchRule(index, { from })} placeholder={t("policy.privateNetwork.from")} aria-label={t("policy.privateNetwork.from")} disabled={!grantEditable} style={{ flex: "1 1 170px" }} />
                  <Typography.Text aria-hidden>{rule.full ? "↔" : "→"}</Typography.Text>
                  <Select options={options} value={rule.to || undefined} onChange={(to) => patchRule(index, { to })} placeholder={t("policy.privateNetwork.to")} aria-label={t("policy.privateNetwork.to")} disabled={!grantEditable} style={{ flex: "1 1 170px" }} />
                  {mode(rule.full, (full) => patchRule(index, { full }))}
                  {!rule.full && ports(rule.tcp, (tcp) => patchRule(index, { tcp }), "TCP")}
                  {!rule.full && ports(rule.udp, (udp) => patchRule(index, { udp }), "UDP")}
                  <Button aria-label={t("policy.privateNetwork.remove")} icon={<DeleteOutlined />} danger disabled={!grantEditable} onClick={() => setDraft({ ...draft, rules: draft.rules.filter((_, i) => i !== index) })} />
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
