import type { ReactNode } from "react";
import {
  CheckCircleOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  ExclamationCircleOutlined,
  MinusCircleOutlined,
  QuestionCircleOutlined,
  StopOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import type { AccountRule } from "../../api/policy";
import type { TFunction, TranslationKey } from "../../i18n";
import type { AttentionKind, DeviceView } from "./model";

export function formatBytes(amount: number): string {
  const exponent = Math.min(4, Math.floor(Math.log2(Math.max(1, amount)) / 10));
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  return `${(amount / 1024 ** exponent).toFixed(exponent ? 1 : 0)} ${units[exponent]}`;
}

export function formatEpochSeconds(seconds: number | null): string {
  if (!seconds) return "—";
  return new Date(seconds * 1000).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function RawSymbol({ value }: { value?: string | null }) {
  if (!value) return null;
  return <code className="policy-raw-code">{value}</code>;
}

const KNOWN_TARGETS = new Set([
  "auto",
  "local",
  "direct",
  "gateway",
  "reject",
  "deny",
  "inherit",
]);

export function formatTargetLabel(target: string, t: TFunction): string {
  if (KNOWN_TARGETS.has(target)) {
    return t(`policy.target.${target}` as TranslationKey);
  }
  return target;
}

const KNOWN_DNS = new Set([
  "cn",
  "global",
  "system",
  "fakeip",
  "ip_bypass",
  "client_default",
  "none",
]);

export function formatDnsLabel(dns: string, t: TFunction): string {
  if (KNOWN_DNS.has(dns)) {
    return t(`policy.dns.${dns}` as TranslationKey);
  }
  return dns;
}

export function formatRoleLabel(roleKey: string, t: TFunction): string {
  const translationKey = `policy.role.${roleKey}` as TranslationKey;
  const label = t(translationKey);
  return label === translationKey ? roleKey : label;
}

export function renderRuleActions(rule: AccountRule, t: TFunction): ReactNode {
  const segments: ReactNode[] = [];
  if (rule.target) {
    segments.push(
      <span key="target">
        {formatTargetLabel(rule.target, t)}
        <RawSymbol value={`target=${rule.target}`} />
      </span>,
    );
  }
  if (rule.dns) {
    segments.push(
      <span key="dns">
        {formatDnsLabel(rule.dns, t)}
        <RawSymbol value={`dns=${rule.dns}`} />
      </span>,
    );
  }
  if (rule.ipv4_only === true) {
    segments.push(
      <span key="ipv4-on">
        {t("policy.transport.ipv4Only")}
        <RawSymbol value="ipv4_only=true" />
      </span>,
    );
  } else if (rule.ipv4_only === false) {
    segments.push(
      <span key="ipv4-off">
        {t("policy.transport.dualStack")}
        <RawSymbol value="ipv4_only=false" />
      </span>,
    );
  }
  if (rule.no_quic === true) {
    segments.push(
      <span key="quic-off">
        {t("policy.transport.noQuic")}
        <RawSymbol value="no_quic=true" />
      </span>,
    );
  } else if (rule.no_quic === false) {
    segments.push(
      <span key="quic-on">
        {t("policy.transport.allowQuic")}
        <RawSymbol value="no_quic=false" />
      </span>,
    );
  }
  return (
    <>
      {segments.map((segment, index) => (
        <span key={index}>
          {index > 0 ? " · " : null}
          {segment}
        </span>
      ))}
    </>
  );
}

export function attentionPillClass(kind: AttentionKind): string {
  switch (kind) {
    case "listener_blocked":
    case "version_mixed":
      return "policy-pill policy-pill-danger";
    case "behind_revision":
    case "shared_only":
    case "partial_fetch":
      return "policy-pill policy-pill-amber";
    case "fetched_unconfirmed":
      return "policy-pill policy-pill-amber-dashed";
    case "no_fetch_recorded":
    case "fixed_or_disabled":
    default:
      return "policy-pill policy-pill-neutral";
  }
}

export function attentionIcon(kind: AttentionKind): ReactNode {
  switch (kind) {
    case "listener_blocked":
      return <CloseCircleOutlined />;
    case "version_mixed":
      return <ExclamationCircleOutlined />;
    case "behind_revision":
      return <ClockCircleOutlined />;
    case "shared_only":
    case "partial_fetch":
      return <WarningOutlined />;
    case "no_fetch_recorded":
      return <MinusCircleOutlined />;
    case "fetched_unconfirmed":
      return <QuestionCircleOutlined />;
    case "fixed_or_disabled":
      return <StopOutlined />;
    default:
      return <CheckCircleOutlined />;
  }
}

export function AttentionPill({
  kind,
  t,
}: {
  kind: AttentionKind;
  t: TFunction;
}) {
  return (
    <span className={attentionPillClass(kind)}>
      {attentionIcon(kind)}
      <span>{t(`policy.attention.${kind}` as TranslationKey)}</span>
    </span>
  );
}

export function formatAttentionNote(
  device: DeviceView,
  publishedRevision: number,
  t: TFunction,
): string {
  if (device.attentionKind === "listener_blocked") {
    return device.needsTuic
      ? t("policy.attentionNote.listener_blocked_tuic")
      : t("policy.attentionNote.listener_blocked");
  }
  if (device.attentionKind === "behind_revision") {
    return t("policy.attentionNote.behind_revision", {
      rev: publishedRevision,
    });
  }
  if (device.attentionKind === "partial_fetch") {
    return t("policy.attentionNote.partial_fetch", {
      total: device.fetches.total,
    });
  }
  if (device.attentionKind === "fetched_unconfirmed") {
    return t("policy.attentionNote.fetched_unconfirmed", {
      rev: publishedRevision,
    });
  }
  return t(`policy.attentionNote.${device.attentionKind}` as TranslationKey);
}

export function formatFetchBadge(
  device: DeviceView,
  publishedRevision: number,
  t: TFunction,
): { text: string; className: string } {
  if (!device.enabled || device.target !== "auto") {
    return {
      text: t("policy.table.stateFetchNa"),
      className: "policy-pill policy-pill-neutral",
    };
  }
  if (device.attentionKind === "listener_blocked") {
    return {
      text: t("policy.table.stateFetchBlocked"),
      className: "policy-pill policy-pill-danger",
    };
  }
  if (device.fetches.total === 0) {
    return {
      text: t("policy.table.stateFetchNone"),
      className: "policy-pill policy-pill-neutral",
    };
  }
  if (device.fetches.mixed) {
    return {
      text: t("policy.table.stateFetchMixed", {
        current: device.fetches.currentCount,
        rev: publishedRevision,
        other: device.fetches.total - device.fetches.currentCount,
      }),
      className: "policy-pill policy-pill-danger",
    };
  }
  if (device.attentionKind === "behind_revision") {
    return {
      text: t("policy.table.stateFetchBehind", {
        total: device.fetches.total,
        oldRev: device.fetches.revisionKeys[0] ?? 0,
      }),
      className: "policy-pill policy-pill-amber",
    };
  }
  if (device.attentionKind === "shared_only") {
    return {
      text: t("policy.table.stateFetchSharedOnly"),
      className: "policy-pill policy-pill-amber",
    };
  }
  if (device.attentionKind === "fetched_unconfirmed") {
    return {
      text: t("policy.table.stateFetchFull", { rev: publishedRevision }),
      className: "policy-pill policy-pill-blue",
    };
  }
  return {
    text: t("policy.table.stateFetchPartial", {
      count: device.fetches.currentCount,
      rev: publishedRevision,
    }),
    className: "policy-pill policy-pill-amber",
  };
}

export function formatApplyBadge(
  device: DeviceView,
  t: TFunction,
): { text: string; className: string } {
  if (!device.enabled || device.target === "deny") {
    return {
      text: t("policy.table.stateApplyGatewayDeny"),
      className: "policy-pill policy-pill-neutral",
    };
  }
  if (device.target === "inherit") {
    return {
      text: t("policy.table.stateApplyInherit"),
      className: "policy-pill policy-pill-neutral",
    };
  }
  if (device.target !== "auto") {
    return {
      text: t("policy.table.stateApplyGatewayFixed"),
      className: "policy-pill policy-pill-teal",
    };
  }
  return {
    text: t("policy.table.stateApplyUnconfirmed"),
    className: "policy-pill policy-pill-amber-dashed",
  };
}
