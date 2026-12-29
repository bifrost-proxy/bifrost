import { useEffect, useMemo } from "react";
import {
  Alert,
  App,
  Button,
  Collapse,
  Descriptions,
  Divider,
  Drawer,
  Flex,
  Form,
  Grid,
  Input,
  InputNumber,
  Popconfirm,
  Select,
  Space,
  Tag,
  Typography,
} from "antd";
import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  DeleteOutlined,
  PlusOutlined,
} from "@ant-design/icons";
import {
  move,
  type AccountRule,
  type Entity,
  type Policy,
} from "../../api/policy";
import { useI18n, type TranslationKey } from "../../i18n";
import type { DagNode, PolicyDagProjection, PolicyScope } from "./dag";
import type { DeviceView } from "./model";
import { formatTargetLabel } from "./helpers";

interface PolicyNodeEditorProps {
  doc: Policy;
  projection: PolicyDagProjection;
  node: DagNode | null;
  showRaw: boolean;
  deviceViews: DeviceView[];
  onClose: () => void;
  onSelectNodeById: (nodeId: string) => void;
  onDocChange: (next: Policy) => void;
  onSwitchScope: (scope: PolicyScope) => void;
  onJumpAccounts: (accountKey?: string) => void;
}

function linesToList(raw: string | undefined): string[] {
  return (raw ?? "")
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
}

function listToLines(value: unknown): string {
  if (Array.isArray(value)) {
    return value.map((item) => String(item)).join("\n");
  }
  return typeof value === "string" ? value : "";
}

function buildAccountRule(
  existing: AccountRule | undefined,
  values: {
    pattern: string;
    target?: string | null;
    dns?: string | null;
    ipv4_only?: boolean | null;
    no_quic?: boolean | null;
  },
): AccountRule {
  const base: Record<string, unknown> = existing ? { ...existing } : {};
  base.pattern = values.pattern.trim();
  for (const key of ["target", "dns", "ipv4_only", "no_quic"] as const) {
    const nextValue = values[key];
    if (nextValue === undefined || nextValue === null || nextValue === "") {
      delete base[key];
    } else {
      base[key] = nextValue;
    }
  }
  return base as unknown as AccountRule;
}

function formatInspectorTitle(
  node: DagNode | null,
  t: ReturnType<typeof useI18n>["t"],
): string {
  if (!node) return t("policy.nodeInspector.title");
  const ref = node.entityRef;
  let suffix = node.title;
  if (ref.kind === "global_entry") {
    suffix = t("policy.dag.entryGlobalTitle");
  } else if (ref.kind === "plan_entry") {
    suffix = t("policy.dag.entryPlanTitle", { id: ref.planId });
  } else if (ref.kind === "assignment_entry") {
    suffix = t("policy.dag.entryAssignmentTitle", {
      id: `${ref.protocol}/${ref.user}`,
    });
  } else if (ref.kind === "dns") {
    suffix = t(`policy.dag.dnsName.${ref.dnsKey}` as TranslationKey);
  } else if (ref.kind === "builtin_exit") {
    suffix = formatTargetLabel(ref.target, t);
  } else if (ref.kind === "inherit_global") {
    suffix = t("policy.dag.inheritGlobalTitle");
  } else if (ref.kind === "gateway_continue") {
    suffix = t("policy.dag.gatewayContinueTitle");
  } else if (ref.kind === "client_private_ip") {
    suffix = t("policy.dag.clientPrivateIpTitle");
  } else if (ref.kind === "fallback") {
    suffix = t("policy.dag.fallbackTitle");
  }
  return `${t("policy.nodeInspector.title")} · ${suffix}`;
}

export default function PolicyNodeEditor({
  doc,
  projection,
  node,
  showRaw,
  deviceViews,
  onClose,
  onSelectNodeById,
  onDocChange,
  onSwitchScope,
  onJumpAccounts,
}: PolicyNodeEditorProps) {
  const { t } = useI18n();
  const { message } = App.useApp();
  const narrow = !Grid.useBreakpoint().md;
  const [routeForm] = Form.useForm();
  const [setForm] = Form.useForm();
  const [ruleForm] = Form.useForm();
  const [groupForm] = Form.useForm();
  const groupMode = Form.useWatch("mode", groupForm);
  const pool = ["weighted", "affinity", "least"].includes(groupMode);
  const members: string[] = Form.useWatch("options", groupForm) ?? [];
  const [nodeForm] = Form.useForm();

  const ref = node?.entityRef ?? null;

  const nodeIds = useMemo(
    () => doc.nodes.map((item) => String(item.id ?? "")),
    [doc.nodes],
  );
  const setIds = useMemo(
    () => doc.sets.map((item) => String(item.id ?? "")),
    [doc.sets],
  );
  const groupIds = useMemo(
    () => doc.groups.map((item) => String(item.id ?? "")),
    [doc.groups],
  );

  const activeRoute =
    ref?.kind === "route" ? doc.routes[ref.routeIndex] : undefined;
  const activeSetIndex =
    ref?.kind === "route"
      ? doc.sets.findIndex((item) => String(item.id ?? "") === ref.setId)
      : -1;
  const activeSet = activeSetIndex >= 0 ? doc.sets[activeSetIndex] : undefined;

  const activeGroupIndex =
    ref?.kind === "group"
      ? doc.groups.findIndex((item) => String(item.id ?? "") === ref.groupId)
      : -1;
  const activeGroup =
    activeGroupIndex >= 0 ? doc.groups[activeGroupIndex] : undefined;

  const activeNodeIndex =
    ref?.kind === "node"
      ? doc.nodes.findIndex((item) => String(item.id ?? "") === ref.nodeId)
      : -1;
  const activeNode =
    activeNodeIndex >= 0 ? doc.nodes[activeNodeIndex] : undefined;

  const activePlan =
    ref?.kind === "plan_rule" || ref?.kind === "plan_entry"
      ? (doc.plans ?? []).find((item) => item.id === ref.planId)
      : undefined;
  const activePlanRule =
    ref?.kind === "plan_rule" && activePlan
      ? activePlan.rules[ref.ruleIndex]
      : undefined;

  const activeAssignment =
    ref?.kind === "assignment_rule" || ref?.kind === "assignment_entry"
      ? (doc.assignments ?? []).find(
          (item) => item.protocol === ref.protocol && item.user === ref.user,
        )
      : undefined;
  const activeAssignmentRule =
    ref?.kind === "assignment_rule" && activeAssignment
      ? activeAssignment.rules[ref.ruleIndex]
      : undefined;

  useEffect(() => {
    if (!node) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (
        document.querySelector(
          ".ant-select-dropdown:not(.ant-select-dropdown-hidden)",
        ) ||
        document.querySelector(".ant-popconfirm:not(.ant-popover-hidden)")
      ) {
        return;
      }
      onClose();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [node, onClose]);

  useEffect(() => {
    if (!ref) return;
    if (ref.kind === "route" && activeRoute) {
      routeForm.setFieldsValue({
        set: String(activeRoute.set ?? ""),
        group: String(activeRoute.group ?? ""),
        transport: String(activeRoute.transport ?? "standard"),
      });
    }
    if (ref.kind === "route" && activeSet) {
      setForm.setFieldsValue({
        id: String(activeSet.id ?? ""),
        entries: listToLines(activeSet.entries),
        srs: typeof activeSet.srs === "string" ? activeSet.srs : "",
      });
    }
    if (ref.kind === "plan_rule" && activePlanRule) {
      ruleForm.setFieldsValue({
        pattern: activePlanRule.pattern,
        target: activePlanRule.target ?? undefined,
        dns: activePlanRule.dns ?? undefined,
        ipv4_only:
          typeof activePlanRule.ipv4_only === "boolean"
            ? activePlanRule.ipv4_only
            : undefined,
        no_quic:
          typeof activePlanRule.no_quic === "boolean"
            ? activePlanRule.no_quic
            : undefined,
      });
    }
    if (ref.kind === "assignment_rule" && activeAssignmentRule) {
      ruleForm.setFieldsValue({
        pattern: activeAssignmentRule.pattern,
        target: activeAssignmentRule.target ?? undefined,
        dns: activeAssignmentRule.dns ?? undefined,
        ipv4_only:
          typeof activeAssignmentRule.ipv4_only === "boolean"
            ? activeAssignmentRule.ipv4_only
            : undefined,
        no_quic:
          typeof activeAssignmentRule.no_quic === "boolean"
            ? activeAssignmentRule.no_quic
            : undefined,
      });
    }
    if (ref.kind === "group" && activeGroup) {
      groupForm.setFieldsValue({
        id: String(activeGroup.id ?? ""),
        weights: activeGroup.weights ?? {},
        mode: String(activeGroup.mode ?? "select"),
        options: Array.isArray(activeGroup.options)
          ? activeGroup.options.map(String)
          : [],
        default: String(activeGroup.default ?? "auto"),
      });
    }
    if (ref.kind === "node" && activeNode) {
      const tlsObj =
        activeNode.tls && typeof activeNode.tls === "object"
          ? (activeNode.tls as { server_name?: string })
          : undefined;
      nodeForm.setFieldsValue({
        id: String(activeNode.id ?? ""),
        endpoint: String(activeNode.endpoint ?? ""),
        credential: String(activeNode.credential ?? ""),
        server_name: String(tlsObj?.server_name ?? ""),
        udp_relay_mode:
          typeof activeNode.udp_relay_mode === "string"
            ? activeNode.udp_relay_mode
            : undefined,
      });
    }
  }, [
    activeAssignmentRule,
    activeGroup,
    activeNode,
    activePlanRule,
    activeRoute,
    activeSet,
    groupForm,
    nodeForm,
    ref,
    routeForm,
    ruleForm,
    setForm,
  ]);

  const backingJson = useMemo(() => {
    if (!ref) return null;
    switch (ref.kind) {
      case "route":
        return {
          route: activeRoute ?? null,
          set: activeSet ?? null,
        };
      case "plan_rule":
        return activePlanRule ?? null;
      case "assignment_rule":
        return activeAssignmentRule ?? null;
      case "group":
        return activeGroup ?? null;
      case "node":
        return activeNode ?? null;
      case "global_entry":
        return {
          routes: doc.routes.length,
          sets: doc.sets.length,
          groups: doc.groups.length,
          nodes: doc.nodes.length,
        };
      case "plan_entry":
        return activePlan ?? null;
      case "assignment_entry":
        return activeAssignment ?? null;
      case "dns": {
        const sources = projection.dnsFeedSources[ref.dnsKey] ?? [];
        return {
          dnsKey: ref.dnsKey,
          sources,
          precedenceOrder: projection.dnsPrecedenceOrder,
          ipBypassedCount: projection.ipBypassedCount,
        };
      }
      case "broken":
        return ref;
      default:
        return {
          scope: projection.scope,
          perspective: projection.perspective,
          ref,
        };
    }
  }, [
    activeAssignment,
    activeAssignmentRule,
    activeGroup,
    activeNode,
    activePlan,
    activePlanRule,
    activeRoute,
    activeSet,
    doc.groups.length,
    doc.nodes.length,
    doc.routes.length,
    doc.sets.length,
    projection.dnsFeedSources,
    projection.dnsPrecedenceOrder,
    projection.ipBypassedCount,
    projection.perspective,
    projection.scope,
    ref,
  ]);

  function handleSaveRoute(values: {
    set: string;
    group: string;
    transport: string;
  }) {
    if (ref?.kind !== "route" || !activeRoute) return;
    const nextRoutes = doc.routes.slice();
    nextRoutes[ref.routeIndex] = {
      ...activeRoute,
      set: values.set,
      group: values.group,
      transport: values.transport,
    };
    onDocChange({ ...doc, routes: nextRoutes });
    message.success(t("policy.inspector.saved"));
  }

  function handleSaveSet(values: {
    id: string;
    entries?: string;
    srs?: string;
  }) {
    if (activeSetIndex < 0 || !activeSet) return;
    const nextSets = doc.sets.slice();
    const nextEntries = linesToList(values.entries);
    const trimmedSrs = typeof values.srs === "string" ? values.srs.trim() : "";
    const updated: Entity = {
      ...activeSet,
      id: values.id.trim(),
      entries: nextEntries,
      srs: trimmedSrs ? trimmedSrs : null,
    };
    nextSets[activeSetIndex] = updated;

    const oldId = String(activeSet.id ?? "");
    const newId = values.id.trim();
    const nextRoutes =
      oldId && newId && oldId !== newId
        ? doc.routes.map((route) =>
            String(route.set ?? "") === oldId
              ? { ...route, set: newId }
              : route,
          )
        : doc.routes;

    onDocChange({ ...doc, sets: nextSets, routes: nextRoutes });
    message.success(t("policy.inspector.saved"));
  }

  function handleMoveRoute(offset: -1 | 1) {
    if (ref?.kind !== "route") return;
    const nextRoutes = move(doc.routes, ref.routeIndex, offset);
    onDocChange({ ...doc, routes: nextRoutes });
    const targetIndex = ref.routeIndex + offset;
    if (targetIndex >= 0 && targetIndex < nextRoutes.length) {
      onSelectNodeById(
        `match:route:${targetIndex}:${String(nextRoutes[targetIndex].set ?? "")}`,
      );
    }
  }

  function handleDeleteRoute() {
    if (ref?.kind !== "route") return;
    onDocChange({
      ...doc,
      routes: doc.routes.filter((_, idx) => idx !== ref.routeIndex),
    });
    onClose();
  }

  function handleSaveAccountRule(values: {
    pattern: string;
    target?: string | null;
    dns?: string | null;
    ipv4_only?: boolean | null;
    no_quic?: boolean | null;
  }) {
    if (ref?.kind === "plan_rule" && activePlan) {
      const nextPlans = (doc.plans ?? []).map((plan) => {
        if (plan.id !== ref.planId) return plan;
        const nextRules = plan.rules.slice();
        nextRules[ref.ruleIndex] = buildAccountRule(
          nextRules[ref.ruleIndex],
          values,
        );
        return { ...plan, rules: nextRules };
      });
      onDocChange({ ...doc, plans: nextPlans });
      message.success(t("policy.inspector.saved"));
      return;
    }
    if (ref?.kind === "assignment_rule" && activeAssignment) {
      const nextAssignments = (doc.assignments ?? []).map((assignment) => {
        if (
          assignment.protocol !== ref.protocol ||
          assignment.user !== ref.user
        ) {
          return assignment;
        }
        const nextRules = assignment.rules.slice();
        nextRules[ref.ruleIndex] = buildAccountRule(
          nextRules[ref.ruleIndex],
          values,
        );
        return { ...assignment, rules: nextRules };
      });
      onDocChange({ ...doc, assignments: nextAssignments });
      message.success(t("policy.inspector.saved"));
    }
  }

  function handleMoveAccountRule(offset: -1 | 1) {
    if (ref?.kind === "plan_rule" && activePlan) {
      const targetIndex = ref.ruleIndex + offset;
      if (targetIndex < 0 || targetIndex >= activePlan.rules.length) return;
      const nextPlans = (doc.plans ?? []).map((plan) => {
        if (plan.id !== ref.planId) return plan;
        const nextRules = plan.rules.slice();
        [nextRules[ref.ruleIndex], nextRules[targetIndex]] = [
          nextRules[targetIndex],
          nextRules[ref.ruleIndex],
        ];
        return { ...plan, rules: nextRules };
      });
      onDocChange({ ...doc, plans: nextPlans });
      onSelectNodeById(`match:plan_rule:${ref.planId}:${targetIndex}`);
      return;
    }
    if (ref?.kind === "assignment_rule" && activeAssignment) {
      const targetIndex = ref.ruleIndex + offset;
      if (targetIndex < 0 || targetIndex >= activeAssignment.rules.length) {
        return;
      }
      const nextAssignments = (doc.assignments ?? []).map((assignment) => {
        if (
          assignment.protocol !== ref.protocol ||
          assignment.user !== ref.user
        ) {
          return assignment;
        }
        const nextRules = assignment.rules.slice();
        [nextRules[ref.ruleIndex], nextRules[targetIndex]] = [
          nextRules[targetIndex],
          nextRules[ref.ruleIndex],
        ];
        return { ...assignment, rules: nextRules };
      });
      onDocChange({ ...doc, assignments: nextAssignments });
      onSelectNodeById(
        `match:assignment_rule:${ref.protocol}/${ref.user}:${targetIndex}`,
      );
    }
  }

  function handleDeleteAccountRule() {
    if (ref?.kind === "plan_rule" && activePlan) {
      const nextPlans = (doc.plans ?? []).map((plan) =>
        plan.id === ref.planId
          ? {
              ...plan,
              rules: plan.rules.filter((_, idx) => idx !== ref.ruleIndex),
            }
          : plan,
      );
      onDocChange({ ...doc, plans: nextPlans });
      onClose();
      return;
    }
    if (ref?.kind === "assignment_rule" && activeAssignment) {
      const nextAssignments = (doc.assignments ?? []).map((assignment) =>
        assignment.protocol === ref.protocol && assignment.user === ref.user
          ? {
              ...assignment,
              rules: assignment.rules.filter((_, idx) => idx !== ref.ruleIndex),
            }
          : assignment,
      );
      onDocChange({ ...doc, assignments: nextAssignments });
      onClose();
    }
  }

  function handleSaveGroup(values: {
    id: string;
    mode: string;
    options: string[];
    weights?: Record<string, number>;
    default: string;
  }) {
    if (activeGroupIndex < 0 || !activeGroup) return;
    const oldId = String(activeGroup.id ?? "");
    const newId = values.id.trim();
    const nextGroups = doc.groups.slice();
    nextGroups[activeGroupIndex] = {
      ...activeGroup,
      id: newId,
      mode: values.mode,
      options: values.options,
      weights: pool
        ? Object.fromEntries(
            values.options.map((id) => [id, values.weights?.[id] ?? 1]),
          )
        : {},
      default: pool ? values.options[0] : values.default,
    };
    const nextRoutes =
      oldId && newId && oldId !== newId
        ? doc.routes.map((route) =>
            String(route.group ?? "") === oldId
              ? { ...route, group: newId }
              : route,
          )
        : doc.routes;
    const bindings =
      oldId && oldId !== newId
        ? doc.bindings.map((b) =>
            b.target === oldId ? { ...b, target: newId } : b,
          )
        : doc.bindings;
    onDocChange({ ...doc, groups: nextGroups, routes: nextRoutes, bindings });
    message.success(t("policy.inspector.saved"));
  }

  function handleSaveNode(values: {
    id: string;
    endpoint: string;
    credential: string;
    server_name?: string;
    udp_relay_mode?: string;
  }) {
    if (activeNodeIndex < 0 || !activeNode) return;
    const oldId = String(activeNode.id ?? "");
    const newId = values.id.trim();
    const nextNodes = doc.nodes.slice();
    const serverName = values.server_name?.trim();
    const udpMode = values.udp_relay_mode?.trim();
    const updatedNode: Entity = {
      ...activeNode,
      id: newId,
      endpoint: values.endpoint.trim(),
      credential: values.credential.trim(),
    };
    if (serverName) {
      updatedNode.tls = { server_name: serverName };
    } else {
      delete updatedNode.tls;
    }
    if (udpMode && values.endpoint.trim().startsWith("tuic://")) {
      updatedNode.udp_relay_mode = udpMode;
    } else {
      delete updatedNode.udp_relay_mode;
    }
    nextNodes[activeNodeIndex] = updatedNode;
    const renamed = Boolean(oldId && newId && oldId !== newId);
    const nextGroups = renamed
      ? doc.groups.map((group) => ({
          ...group,
          ...(group.weights && typeof group.weights === "object"
            ? {
                weights: Object.fromEntries(
                  Object.entries(group.weights as Record<string, number>).map(
                    ([id, w]) => [id === oldId ? newId : id, w],
                  ),
                ),
              }
            : {}),
          default:
            String(group.default ?? "") === oldId ? newId : group.default,
          options: Array.isArray(group.options)
            ? group.options.map((opt) => (opt === oldId ? newId : opt))
            : group.options,
        }))
      : doc.groups;
    const nextPlans = renamed
      ? doc.plans?.map((plan) => ({
          ...plan,
          rules: plan.rules.map((rule) =>
            rule.target === oldId ? { ...rule, target: newId } : rule,
          ),
        }))
      : doc.plans;
    const nextAssignments = renamed
      ? doc.assignments?.map((assignment) => ({
          ...assignment,
          rules: assignment.rules.map((rule) =>
            rule.target === oldId ? { ...rule, target: newId } : rule,
          ),
        }))
      : doc.assignments;
    const nextBindings = renamed
      ? doc.bindings.map((binding) =>
          String(binding.target ?? "") === oldId
            ? { ...binding, target: newId }
            : binding,
        )
      : doc.bindings;
    onDocChange({
      ...doc,
      nodes: nextNodes,
      groups: nextGroups,
      bindings: nextBindings,
      ...(nextPlans !== undefined ? { plans: nextPlans } : {}),
      ...(nextAssignments !== undefined
        ? { assignments: nextAssignments }
        : {}),
    });
    message.success(t("policy.inspector.saved"));
  }

  function handleRepairBroken() {
    if (ref?.kind !== "broken") return;
    if (ref.missingKind === "set") {
      onDocChange({
        ...doc,
        sets: [...doc.sets, { id: ref.missingId, entries: [] }],
      });
    } else if (ref.missingKind === "group") {
      onDocChange({
        ...doc,
        groups: [
          ...doc.groups,
          {
            id: ref.missingId,
            mode: "select",
            options: ["auto", "direct"],
            default: "auto",
          },
        ],
      });
    } else if (ref.missingKind === "node") {
      onDocChange({
        ...doc,
        nodes: [
          ...doc.nodes,
          {
            id: ref.missingId,
            endpoint: "127.0.0.1:443",
            credential: ref.missingId,
          },
        ],
      });
    } else if (ref.missingKind === "plan") {
      onDocChange({
        ...doc,
        plans: [...(doc.plans ?? []), { id: ref.missingId, rules: [] }],
      });
    }
    message.success(t("policy.inspector.saved"));
    onClose();
  }

  const ruleTargetOptions = [
    { value: "local", label: formatTargetLabel("local", t) },
    { value: "gateway", label: formatTargetLabel("gateway", t) },
    { value: "reject", label: formatTargetLabel("reject", t) },
    { value: "direct", label: formatTargetLabel("direct", t) },
    ...nodeIds.map((id) => ({ value: id, label: id })),
  ];

  const groupExitOptions = ["auto", "direct", "local", ...nodeIds].map(
    (value) => ({
      value,
      label: formatTargetLabel(value, t),
    }),
  );

  const renderBody = () => {
    if (!node || !ref) return null;

    if (ref.kind === "route" && activeRoute) {
      return (
        <Flex vertical gap={16}>
          <Flex justify="space-between" align="center" wrap gap={8}>
            <Typography.Text strong>
              {t("policy.inspector.routeSection", {
                rank: ref.routeIndex + 1,
              })}
            </Typography.Text>
            <Space size={6}>
              <Button
                size="small"
                icon={<ArrowUpOutlined />}
                disabled={ref.routeIndex === 0}
                onClick={() => handleMoveRoute(-1)}
              >
                {t("policy.inspector.moveUp")}
              </Button>
              <Button
                size="small"
                icon={<ArrowDownOutlined />}
                disabled={ref.routeIndex >= doc.routes.length - 1}
                onClick={() => handleMoveRoute(1)}
              >
                {t("policy.inspector.moveDown")}
              </Button>
              <Popconfirm
                title={t("policy.inspector.delete")}
                onConfirm={handleDeleteRoute}
              >
                <Button size="small" danger icon={<DeleteOutlined />} />
              </Popconfirm>
            </Space>
          </Flex>

          <Form form={routeForm} layout="vertical" onFinish={handleSaveRoute}>
            <Form.Item
              name="set"
              label={t("policy.field.set")}
              rules={[{ required: true }]}
            >
              <Select
                options={Array.from(new Set([...setIds, ref.setId]))
                  .filter(Boolean)
                  .map((id) => ({ value: id, label: id }))}
              />
            </Form.Item>
            <Form.Item
              name="group"
              label={t("policy.field.group")}
              rules={[{ required: true }]}
            >
              <Select
                options={Array.from(new Set([...groupIds, ref.groupId]))
                  .filter(Boolean)
                  .map((id) => ({ value: id, label: id }))}
              />
            </Form.Item>
            <Form.Item
              name="transport"
              label={t("policy.field.transport")}
              rules={[{ required: true }]}
            >
              <Select
                options={[
                  { value: "standard", label: "standard (Global / CN DNS)" },
                  { value: "tcp", label: "tcp (IPv4-only + no-QUIC)" },
                  { value: "fakeip", label: "fakeip (FakeIP DNS)" },
                  {
                    value: "fakeip-tcp",
                    label: "fakeip-tcp (FakeIP + no-QUIC)",
                  },
                ]}
              />
            </Form.Item>
            <Button type="primary" htmlType="submit">
              {t("policy.inspector.save")}
            </Button>
          </Form>

          {activeSet && (
            <>
              <Divider style={{ margin: "4px 0" }} />
              <Typography.Text strong>
                {t("policy.inspector.setSection")}: {String(activeSet.id ?? "")}
              </Typography.Text>
              <Form form={setForm} layout="vertical" onFinish={handleSaveSet}>
                <Form.Item
                  name="id"
                  label={t("policy.field.id")}
                  rules={[{ required: true, whitespace: true }]}
                >
                  <Input />
                </Form.Item>
                <Form.Item
                  name="entries"
                  label={t("policy.inspector.editSetEntries")}
                >
                  <Input.TextArea
                    rows={5}
                    style={{ fontFamily: "var(--policy-mono)" }}
                    placeholder={"example.org\n192.0.2.0/24"}
                  />
                </Form.Item>
                <Form.Item name="srs" label={t("policy.inspector.editSetSrs")}>
                  <Input
                    allowClear
                    placeholder="https://raw.githubusercontent.com/.../rule.srs"
                    style={{ fontFamily: "var(--policy-mono)" }}
                  />
                </Form.Item>
                <Button htmlType="submit">{t("policy.inspector.save")}</Button>
              </Form>
            </>
          )}
        </Flex>
      );
    }

    if (
      (ref.kind === "plan_rule" && activePlanRule) ||
      (ref.kind === "assignment_rule" && activeAssignmentRule)
    ) {
      const totalRules =
        ref.kind === "plan_rule"
          ? (activePlan?.rules.length ?? 0)
          : (activeAssignment?.rules.length ?? 0);
      return (
        <Flex vertical gap={14}>
          <Flex justify="space-between" align="center" wrap gap={8}>
            <Typography.Text strong>
              {ref.kind === "plan_rule"
                ? t("policy.inspector.planRuleSection", {
                    rank: ref.ruleIndex + 1,
                  })
                : t("policy.inspector.assignmentRuleSection", {
                    rank: ref.ruleIndex + 1,
                  })}
            </Typography.Text>
            <Space size={6}>
              <Button
                size="small"
                icon={<ArrowUpOutlined />}
                disabled={ref.ruleIndex === 0}
                onClick={() => handleMoveAccountRule(-1)}
              >
                {t("policy.inspector.moveUp")}
              </Button>
              <Button
                size="small"
                icon={<ArrowDownOutlined />}
                disabled={ref.ruleIndex >= totalRules - 1}
                onClick={() => handleMoveAccountRule(1)}
              >
                {t("policy.inspector.moveDown")}
              </Button>
              <Popconfirm
                title={t("policy.inspector.delete")}
                onConfirm={handleDeleteAccountRule}
              >
                <Button size="small" danger icon={<DeleteOutlined />} />
              </Popconfirm>
            </Space>
          </Flex>

          <Form
            form={ruleForm}
            layout="vertical"
            onFinish={handleSaveAccountRule}
          >
            <Form.Item
              name="pattern"
              label="Pattern"
              rules={[{ required: true, whitespace: true }]}
            >
              <Input placeholder="example.org / 192.0.2.0/24" />
            </Form.Item>
            <Form.Item name="target" label={t("policy.field.target")}>
              <Select allowClear options={ruleTargetOptions} />
            </Form.Item>
            <Form.Item name="dns" label="DNS">
              <Select
                allowClear
                options={[
                  { value: "cn", label: t("policy.dag.dnsName.cn") },
                  { value: "global", label: t("policy.dag.dnsName.global") },
                  { value: "system", label: t("policy.dag.dnsName.system") },
                  { value: "fakeip", label: t("policy.dag.dnsName.fakeip") },
                ]}
              />
            </Form.Item>
            <Form.Item name="ipv4_only" label={t("policy.transport.ipv4Only")}>
              <Select
                allowClear
                options={[
                  { value: true, label: t("policy.transport.ipv4Only") },
                  { value: false, label: t("policy.transport.dualStack") },
                ]}
              />
            </Form.Item>
            <Form.Item name="no_quic" label="UDP 443 / QUIC">
              <Select
                allowClear
                options={[
                  { value: true, label: t("policy.transport.noQuic") },
                  { value: false, label: t("policy.transport.allowQuic") },
                ]}
              />
            </Form.Item>
            <Button type="primary" htmlType="submit">
              {t("policy.inspector.save")}
            </Button>
          </Form>
        </Flex>
      );
    }

    if (ref.kind === "group" && activeGroup) {
      return (
        <Flex vertical gap={14}>
          <Typography.Text strong>
            {t("policy.inspector.groupSection")}: {String(activeGroup.id ?? "")}
          </Typography.Text>
          <Form form={groupForm} layout="vertical" onFinish={handleSaveGroup}>
            <Form.Item
              name="id"
              label={t("policy.field.id")}
              rules={[{ required: true, whitespace: true }]}
            >
              <Input />
            </Form.Item>
            <Form.Item
              name="mode"
              label={t("policy.field.mode")}
              rules={[{ required: true }]}
            >
              <Select
                options={[
                  { value: "select", label: "select" },
                  { value: "fixed", label: "fixed" },
                  { value: "urltest", label: "urltest" },
                  { value: "weighted", label: t("policy.field.weighted") },
                  { value: "least", label: t("policy.field.least") },
                  { value: "affinity", label: t("policy.field.affinity") },
                ]}
              />
            </Form.Item>
            <Form.Item
              name="options"
              label={t("policy.field.options")}
              rules={[{ required: true }]}
            >
              <Select
                mode={pool ? "multiple" : "tags"}
                options={
                  pool
                    ? nodeIds.map((value) => ({ value, label: value }))
                    : groupExitOptions
                }
              />
            </Form.Item>
            {pool ? (
              <>
                <Typography.Text type="secondary">
                  {t("policy.field.weights")}
                </Typography.Text>
                {members.map((id) => (
                  <Form.Item key={id} name={["weights", id]} label={id}>
                    <InputNumber
                      min={0}
                      max={65535}
                      precision={0}
                      placeholder="1"
                    />
                  </Form.Item>
                ))}
              </>
            ) : (
              <Form.Item
                name="default"
                label={t("policy.field.default")}
                rules={[{ required: true }]}
              >
                <Select options={groupExitOptions} />
              </Form.Item>
            )}
            <Button type="primary" htmlType="submit">
              {t("policy.inspector.save")}
            </Button>
          </Form>
        </Flex>
      );
    }

    if (ref.kind === "node" && activeNode) {
      return (
        <Flex vertical gap={14}>
          <Typography.Text strong>
            {t("policy.inspector.nodeSection")}: {String(activeNode.id ?? "")}
          </Typography.Text>
          <Form form={nodeForm} layout="vertical" onFinish={handleSaveNode}>
            <Form.Item
              name="id"
              label={t("policy.field.id")}
              rules={[{ required: true, whitespace: true }]}
            >
              <Input />
            </Form.Item>
            <Form.Item
              name="endpoint"
              label={t("policy.field.endpoint")}
              rules={[
                { required: true, whitespace: true },
                {
                  pattern:
                    /^(trojan|shadowsocks|hysteria2|tuic):\/\/[^/@?#\s]+:\d+$/,
                  message:
                    "Expected trojan://, shadowsocks://, hysteria2://, or tuic:// host:port without credentials",
                },
              ]}
            >
              <Input placeholder="hysteria2://sg.example.org:8445 or tuic://sg.example.org:8446" />
            </Form.Item>
            <Form.Item
              name="credential"
              label={t("policy.field.credential")}
              rules={[{ required: true, whitespace: true }]}
            >
              <Input placeholder="SG_HY2" />
            </Form.Item>
            <Form.Item name="server_name" label="TLS Server Name (SNI)">
              <Input placeholder="sg.example.org (optional)" />
            </Form.Item>
            <Form.Item name="udp_relay_mode" label="TUIC UDP Relay Mode">
              <Select
                allowClear
                placeholder="native (default) or quic (reliable stream)"
                options={[
                  { value: "native", label: "native (QUIC DATAGRAM)" },
                  { value: "quic", label: "quic (reliable uni-stream)" },
                ]}
              />
            </Form.Item>
            <Button type="primary" htmlType="submit">
              {t("policy.inspector.save")}
            </Button>
          </Form>
        </Flex>
      );
    }

    if (ref.kind === "dns") {
      const incomingEdges = projection.edges.filter(
        (edge) => edge.to === node.id && edge.kind === "dns",
      );
      const contributorNodes = incomingEdges
        .map((edge) =>
          projection.matchNodes.find((item) => item.id === edge.from),
        )
        .filter((item): item is DagNode => Boolean(item));

      return (
        <Flex vertical gap={14} data-testid="inspector-dns-panel">
          <Typography.Text strong>
            {t("policy.inspector.dnsSection")}:{" "}
            {t(`policy.dag.dnsName.${ref.dnsKey}` as TranslationKey)}
          </Typography.Text>
          <Alert
            type="info"
            showIcon
            title={t("policy.inspector.dnsRoleDesc")}
          />
          {projection.ipBypassedCount > 0 && (
            <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
              {t("policy.dag.dnsBypassBadge", {
                count: projection.ipBypassedCount,
              })}
            </Typography.Text>
          )}
          <div>
            <Typography.Text
              strong
              style={{ display: "block", marginBottom: 8, fontSize: 13 }}
            >
              {t("policy.inspector.dnsContributors", {
                count: contributorNodes.length,
              })}
            </Typography.Text>
            <Flex vertical gap={8}>
              {contributorNodes.map((contributor) => (
                <div
                  key={contributor.id}
                  className="policy-inspector-list-item"
                >
                  <div>
                    <Typography.Text strong>
                      {contributor.title}
                    </Typography.Text>
                    <div>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 12 }}
                      >
                        {contributor.subtitle}
                      </Typography.Text>
                    </div>
                  </div>
                  <Button
                    size="small"
                    onClick={() => onSelectNodeById(contributor.id)}
                  >
                    {t("policy.inspector.dnsJumpRule")}
                  </Button>
                </div>
              ))}
            </Flex>
          </div>
        </Flex>
      );
    }

    if (ref.kind === "broken") {
      return (
        <Flex vertical gap={14} data-testid="inspector-broken-panel">
          <Alert
            type="error"
            showIcon
            title={t("policy.inspector.brokenSection")}
            description={t("policy.inspector.brokenExplain", {
              kind: ref.missingKind,
              id: ref.missingId,
              source: ref.fromLabel,
            })}
          />
          <Button
            type="primary"
            icon={<PlusOutlined />}
            data-testid="inspector-repair-broken-btn"
            onClick={handleRepairBroken}
          >
            {t("policy.inspector.createMissing", {
              kind: ref.missingKind,
              id: ref.missingId,
            })}
          </Button>
        </Flex>
      );
    }

    if (
      ref.kind === "global_entry" ||
      ref.kind === "plan_entry" ||
      ref.kind === "assignment_entry"
    ) {
      const boundAccounts =
        ref.kind === "global_entry"
          ? deviceViews
          : ref.kind === "plan_entry"
            ? deviceViews.filter((view) => view.plan?.id === ref.planId)
            : deviceViews.filter(
                (view) => view.identityKey === `${ref.protocol}/${ref.user}`,
              );
      return (
        <Flex vertical gap={14}>
          <Typography.Text strong>
            {t("policy.inspector.entrySection")}
          </Typography.Text>
          {ref.kind === "assignment_entry" && activeAssignment && (
            <Flex vertical gap={6}>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                {t("policy.inspector.editPlanInherit")}
              </Typography.Text>
              <Select
                allowClear
                placeholder={t("policy.inspector.noPlanInherit")}
                value={activeAssignment.plan ?? undefined}
                options={(doc.plans ?? []).map((plan) => ({
                  value: plan.id,
                  label: plan.id,
                }))}
                onChange={(nextPlan) => {
                  const nextAssignments = (doc.assignments ?? []).map((item) =>
                    item.protocol === ref.protocol && item.user === ref.user
                      ? { ...item, plan: nextPlan ?? null }
                      : item,
                  );
                  onDocChange({ ...doc, assignments: nextAssignments });
                  message.success(t("policy.inspector.saved"));
                }}
              />
            </Flex>
          )}
          <div>
            <Typography.Text
              strong
              style={{ display: "block", marginBottom: 8, fontSize: 13 }}
            >
              {t("policy.inspector.entryBoundAccounts", {
                count: boundAccounts.length,
              })}
            </Typography.Text>
            {boundAccounts.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                {t("policy.inspector.entryNoAccounts")}
              </Typography.Text>
            ) : (
              <Flex vertical gap={6}>
                {boundAccounts.slice(0, 8).map((account) => (
                  <div
                    key={account.rowKey}
                    className="policy-inspector-list-item"
                  >
                    <Space size={6}>
                      <Tag>{account.protocol}</Tag>
                      <Typography.Text>{account.name}</Typography.Text>
                    </Space>
                    <Button
                      size="small"
                      type="link"
                      onClick={() => onJumpAccounts(account.rowKey)}
                    >
                      {t("policy.inspector.jumpAccounts")}
                    </Button>
                  </div>
                ))}
              </Flex>
            )}
          </div>
          {ref.kind === "plan_entry" && (
            <Popconfirm
              title={t("policy.inspector.deletePlan")}
              onConfirm={() => {
                onDocChange({
                  ...doc,
                  plans: (doc.plans ?? []).filter((p) => p.id !== ref.planId),
                });
                onSwitchScope({ kind: "global" });
                onClose();
              }}
            >
              <Button danger icon={<DeleteOutlined />}>
                {t("policy.inspector.deletePlan")}
              </Button>
            </Popconfirm>
          )}
          {ref.kind === "assignment_entry" && (
            <Popconfirm
              title={t("policy.inspector.deleteAssignment")}
              onConfirm={() => {
                onDocChange({
                  ...doc,
                  assignments: (doc.assignments ?? []).filter(
                    (a) =>
                      !(a.protocol === ref.protocol && a.user === ref.user),
                  ),
                });
                onSwitchScope({ kind: "global" });
                onClose();
              }}
            >
              <Button danger icon={<DeleteOutlined />}>
                {t("policy.inspector.deleteAssignment")}
              </Button>
            </Popconfirm>
          )}
        </Flex>
      );
    }

    if (ref.kind === "inherit_global") {
      return (
        <Flex vertical gap={12}>
          <Typography.Text strong>
            {t("policy.dag.inheritGlobalTitle")}
          </Typography.Text>
          <Typography.Text type="secondary">{node.subtitle}</Typography.Text>
          <Button
            type="primary"
            onClick={() => {
              onSwitchScope({ kind: "global" });
              onClose();
            }}
          >
            {t("policy.inspector.jumpGlobal")}
          </Button>
        </Flex>
      );
    }

    if (ref.kind === "gateway_continue") {
      return (
        <Flex vertical gap={12}>
          <Typography.Text strong>
            {t("policy.dag.gatewayContinueTitle")}
          </Typography.Text>
          <Typography.Text type="secondary">
            {t("policy.inspector.gatewayContinueDesc")}
          </Typography.Text>
        </Flex>
      );
    }

    if (ref.kind === "client_private_ip") {
      return (
        <Flex vertical gap={12}>
          <Typography.Text strong>
            {t("policy.dag.clientPrivateIpTitle")}
          </Typography.Text>
          <Typography.Text type="secondary">
            {t("policy.inspector.clientPrivateIpDesc")}
          </Typography.Text>
        </Flex>
      );
    }

    return (
      <Flex vertical gap={12}>
        <Typography.Text strong>
          {t("policy.inspector.fallbackSection")}
        </Typography.Text>
        <Descriptions size="small" column={1} bordered>
          <Descriptions.Item label={t("policy.dag.perspectiveClient")}>
            {t("policy.inspector.fallbackClientExplain")}
          </Descriptions.Item>
          <Descriptions.Item label={t("policy.dag.perspectiveGateway")}>
            {t("policy.inspector.fallbackGatewayExplain")}
          </Descriptions.Item>
        </Descriptions>
      </Flex>
    );
  };

  return (
    <Drawer
      title={formatInspectorTitle(node, t)}
      rootClassName={`policy-theme-scope${showRaw ? " policy-show-raw" : ""}`}
      size={narrow ? "large" : undefined}
      styles={{ wrapper: { width: narrow ? "100%" : 480 } }}
      open={Boolean(node)}
      onClose={onClose}
      destroyOnHidden
    >
      <Flex vertical gap={16} data-testid="policy-node-inspector">
        {renderBody()}
        {backingJson !== null && (
          <Collapse
            size="small"
            items={[
              {
                key: "json",
                label: t("policy.inspector.jsonBacking"),
                children: (
                  <pre className="policy-inspector-json">
                    {JSON.stringify(backingJson, null, 2)}
                  </pre>
                ),
              },
            ]}
          />
        )}
      </Flex>
    </Drawer>
  );
}
