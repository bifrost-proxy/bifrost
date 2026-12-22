import { useMemo, useState } from "react";
import {
  App,
  Button,
  Dropdown,
  Flex,
  Form,
  Grid,
  Input,
  Modal,
  Segmented,
  Select,
  Space,
  Table,
  Tag,
  Typography,
  type MenuProps,
} from "antd";
import {
  ArrowLeftOutlined,
  BranchesOutlined,
  CheckCircleOutlined,
  DatabaseOutlined,
  ExclamationCircleOutlined,
  ExperimentOutlined,
  HistoryOutlined,
  InfoCircleOutlined,
  MoreOutlined,
  PartitionOutlined,
  PlusOutlined,
  RadarChartOutlined,
  RightOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import type { Policy } from "../../api/policy";
import { useI18n, type TranslationKey } from "../../i18n";
import {
  buildPolicyDag,
  buildPolicyListItems,
  scopeKey,
  type DagNode,
  type DagPerspective,
  type PolicyListEntry,
  type PolicyScope,
} from "./dag";
import type { DeviceView } from "./model";
import PolicyDagView from "./PolicyDagView";
import PolicyNodeEditor from "./PolicyNodeEditor";

type ListFilter = "all" | "global" | "plan" | "assignment";

interface PolicyWorkspaceProps {
  doc: Policy;
  dirty: boolean;
  showRaw: boolean;
  deviceViews: DeviceView[];
  activeScope: PolicyScope | null;
  onSelectScope: (scope: PolicyScope | null) => void;
  onDocChange: (next: Policy) => void;
  onOpenImpact: () => void;
  onOpenChanges: () => void;
  onOpenSimulate: () => void;
  onOpenEvidence: () => void;
  onOpenLibrary: (section?: "sets" | "groups" | "nodes" | "routes" | "bindings") => void;
  onJumpAccounts: (accountKey?: string) => void;
}

function formatEntryTitle(
  entry: PolicyListEntry,
  t: ReturnType<typeof useI18n>["t"],
): string {
  if (entry.scope.kind === "global") {
    return t("policy.list.globalTitle");
  }
  return entry.title;
}

function formatEntryKind(
  entry: PolicyListEntry,
  t: ReturnType<typeof useI18n>["t"],
): string {
  if (entry.scope.kind === "global") return t("policy.list.kindGlobal");
  if (entry.scope.kind === "plan") return t("policy.list.kindPlan");
  return t("policy.list.kindAssignment");
}

export default function PolicyWorkspace({
  doc,
  dirty,
  showRaw,
  deviceViews,
  activeScope,
  onSelectScope,
  onDocChange,
  onOpenImpact,
  onOpenChanges,
  onOpenSimulate,
  onOpenEvidence,
  onOpenLibrary,
  onJumpAccounts,
}: PolicyWorkspaceProps) {
  const { t } = useI18n();
  const { message } = App.useApp();
  const narrow = !Grid.useBreakpoint().md;
  const [filter, setFilter] = useState<ListFilter>("all");
  const [search, setSearch] = useState("");
  const [perspective, setPerspective] = useState<DagPerspective>("client");
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [newPlanOpen, setNewPlanOpen] = useState(false);
  const [newAssignmentOpen, setNewAssignmentOpen] = useState(false);
  const [addRouteOpen, setAddRouteOpen] = useState(false);
  const [addRuleOpen, setAddRuleOpen] = useState(false);
  const [planForm] = Form.useForm<{ id: string }>();
  const [assignmentForm] = Form.useForm<{ account: string; plan?: string }>();
  const [routeForm] = Form.useForm<{
    set: string;
    group: string;
    transport: string;
  }>();
  const [ruleForm] = Form.useForm<{
    pattern: string;
    target?: string;
    dns?: string;
    ipv4_only?: boolean;
    no_quic?: boolean;
  }>();

  const policyEntries = useMemo(
    () => buildPolicyListItems(doc, deviceViews),
    [deviceViews, doc],
  );

  const resolvedScope = useMemo<PolicyScope | null>(() => {
    if (!activeScope) return null;
    const key = scopeKey(activeScope);
    const exists = policyEntries.some((entry) => entry.key === key);
    return exists ? activeScope : { kind: "global" };
  }, [activeScope, policyEntries]);

  const projection = useMemo(() => {
    if (!resolvedScope) return null;
    return buildPolicyDag(doc, resolvedScope, perspective, deviceViews);
  }, [deviceViews, doc, perspective, resolvedScope]);

  const allProjectionNodes = useMemo(() => {
    if (!projection) return new Map<string, DagNode>();
    const map = new Map<string, DagNode>();
    map.set(projection.entryNode.id, projection.entryNode);
    projection.matchNodes.forEach((node) => map.set(node.id, node));
    projection.groupNodes.forEach((node) => map.set(node.id, node));
    projection.exitNodes.forEach((node) => map.set(node.id, node));
    projection.dnsNodes.forEach((node) => map.set(node.id, node));
    return map;
  }, [projection]);

  const selectedNode = selectedNodeId
    ? (allProjectionNodes.get(selectedNodeId) ?? null)
    : null;

  const filteredEntries = useMemo(() => {
    const needle = search.trim().toLowerCase();
    return policyEntries.filter((entry) => {
      if (filter !== "all" && entry.scope.kind !== filter) return false;
      if (!needle) return true;
      const title = formatEntryTitle(entry, t).toLowerCase();
      return (
        title.includes(needle) ||
        entry.title.toLowerCase().includes(needle) ||
        entry.subtitle.toLowerCase().includes(needle)
      );
    });
  }, [filter, policyEntries, search, t]);

  const accountChoiceOptions = useMemo(() => {
    const existingAssignments = new Set(
      (doc.assignments ?? []).map((item) => `${item.protocol}/${item.user}`),
    );
    const map = new Map<string, string>();
    for (const view of deviceViews) {
      if (!existingAssignments.has(view.identityKey)) {
        map.set(view.identityKey, `${view.name} (${view.identityKey})`);
      }
    }
    for (const binding of doc.bindings) {
      const key = `${String(binding.protocol ?? "")}/${String(binding.user ?? "")}`;
      if (key !== "/" && !existingAssignments.has(key) && !map.has(key)) {
        map.set(key, `${String(binding.device || binding.user)} (${key})`);
      }
    }
    return Array.from(map.entries()).map(([value, label]) => ({
      value,
      label,
    }));
  }, [deviceViews, doc.assignments, doc.bindings]);

  function handleOpenPolicy(scope: PolicyScope) {
    setSelectedNodeId(null);
    onSelectScope(scope);
  }

  function handleCreatePlan(values: { id: string }) {
    const id = values.id.trim();
    if ((doc.plans ?? []).some((plan) => plan.id === id)) {
      message.error(t("policy.list.duplicatePlanError"));
      return;
    }
    onDocChange({
      ...doc,
      plans: [...(doc.plans ?? []), { id, rules: [] }],
    });
    planForm.resetFields();
    setNewPlanOpen(false);
    handleOpenPolicy({ kind: "plan", planId: id });
  }

  function handleCreateAssignment(values: { account: string; plan?: string }) {
    const slashIndex = values.account.indexOf("/");
    if (slashIndex <= 0) return;
    const protocol = values.account.slice(0, slashIndex);
    const user = values.account.slice(slashIndex + 1);
    if (
      (doc.assignments ?? []).some(
        (item) => item.protocol === protocol && item.user === user,
      )
    ) {
      message.error(t("policy.list.duplicateAssignmentError"));
      return;
    }
    onDocChange({
      ...doc,
      assignments: [
        ...(doc.assignments ?? []),
        {
          protocol,
          user,
          ...(values.plan ? { plan: values.plan } : {}),
          rules: [],
        },
      ],
    });
    assignmentForm.resetFields();
    setNewAssignmentOpen(false);
    handleOpenPolicy({ kind: "assignment", protocol, user });
  }

  function handleAddRoute(values: {
    set: string;
    group: string;
    transport: string;
  }) {
    const nextRoutes = [
      ...doc.routes,
      {
        set: values.set,
        group: values.group,
        transport: values.transport,
      },
    ];
    onDocChange({ ...doc, routes: nextRoutes });
    routeForm.resetFields();
    setAddRouteOpen(false);
    setSelectedNodeId(`match:route:${nextRoutes.length - 1}:${values.set}`);
  }

  function handleAddRule(values: {
    pattern: string;
    target?: string;
    dns?: string;
    ipv4_only?: boolean;
    no_quic?: boolean;
  }) {
    if (!resolvedScope || resolvedScope.kind === "global") return;
    const newRule = {
      pattern: values.pattern.trim(),
      ...(values.target ? { target: values.target } : {}),
      ...(values.dns ? { dns: values.dns } : {}),
      ...(typeof values.ipv4_only === "boolean"
        ? { ipv4_only: values.ipv4_only }
        : {}),
      ...(typeof values.no_quic === "boolean"
        ? { no_quic: values.no_quic }
        : {}),
    };
    if (resolvedScope.kind === "plan") {
      const nextPlans = (doc.plans ?? []).map((plan) =>
        plan.id === resolvedScope.planId
          ? { ...plan, rules: [...plan.rules, newRule] }
          : plan,
      );
      const targetPlan = nextPlans.find((p) => p.id === resolvedScope.planId);
      onDocChange({ ...doc, plans: nextPlans });
      ruleForm.resetFields();
      setAddRuleOpen(false);
      if (targetPlan) {
        setSelectedNodeId(
          `match:plan_rule:${resolvedScope.planId}:${targetPlan.rules.length - 1}`,
        );
      }
      return;
    }
    const nextAssignments = (doc.assignments ?? []).map((assignment) =>
      assignment.protocol === resolvedScope.protocol &&
      assignment.user === resolvedScope.user
        ? { ...assignment, rules: [...assignment.rules, newRule] }
        : assignment,
    );
    const targetAssignment = nextAssignments.find(
      (a) =>
        a.protocol === resolvedScope.protocol &&
        a.user === resolvedScope.user,
    );
    onDocChange({ ...doc, assignments: nextAssignments });
    ruleForm.resetFields();
    setAddRuleOpen(false);
    if (targetAssignment) {
      setSelectedNodeId(
        `match:assignment_rule:${resolvedScope.protocol}/${resolvedScope.user}:${targetAssignment.rules.length - 1}`,
      );
    }
  }

  function renderSignals(entry: PolicyListEntry) {
    if (entry.brokenCount > 0) {
      return (
        <span className="policy-pill policy-pill-danger">
          <ExclamationCircleOutlined />
          <span>
            {t("policy.list.badgeBroken", { count: entry.brokenCount })}
          </span>
        </span>
      );
    }
    if (entry.hasOverlap) {
      return (
        <span className="policy-pill policy-pill-amber">
          <WarningOutlined />
          <span>{t("policy.list.badgeOverlap")}</span>
        </span>
      );
    }
    if (entry.isEmpty) {
      return (
        <span className="policy-pill policy-pill-neutral">
          <span>{t("policy.list.badgeEmpty")}</span>
        </span>
      );
    }
    return (
      <span className="policy-pill policy-pill-neutral">
        <CheckCircleOutlined />
        <span>{t("policy.list.badgeClean")}</span>
      </span>
    );
  }

  function renderEntrySubtitle(entry: PolicyListEntry): string {
    if (entry.scope.kind === "global") {
      return t("policy.list.globalMeta", {
        routes: doc.routes.length,
        sets: doc.sets.length,
        groups: doc.groups.length,
        nodes: doc.nodes.length,
      });
    }
    if (entry.scope.kind === "plan") {
      return t("policy.list.planMeta", {
        rules: entry.ruleCount,
        accounts: entry.accountCount,
      });
    }
    const assignment = (doc.assignments ?? []).find(
      (item) =>
        entry.scope.kind === "assignment" &&
        item.protocol === entry.scope.protocol &&
        item.user === entry.scope.user,
    );
    const parts = [
      t("policy.list.assignmentMeta", { rules: entry.ruleCount }),
    ];
    if (assignment?.plan) {
      parts.push(
        t("policy.list.assignmentPlanRef", { plan: assignment.plan }),
      );
    }
    if (entry.gateLabel) {
      parts.push(t("policy.list.assignmentGate", { gate: entry.gateLabel }));
    }
    return parts.join(" · ");
  }

  function renderDnsSummary(entry: PolicyListEntry): string {
    if (entry.dnsKeys.length === 0) {
      return t("policy.list.noDns");
    }
    return entry.dnsKeys
      .map((dnsKey) => t(`policy.dag.dnsName.${dnsKey}` as TranslationKey))
      .join(" / ");
  }

  const modalScopeClass = `policy-theme-scope${showRaw ? " policy-show-raw" : ""}`;
  const openAddPrimaryAction = () => {
    if (resolvedScope?.kind === "global") {
      routeForm.setFieldsValue({
        set: String(doc.sets[0]?.id ?? ""),
        group: String(doc.groups[0]?.id ?? ""),
        transport: "standard",
      });
      setAddRouteOpen(true);
    } else {
      ruleForm.resetFields();
      setAddRuleOpen(true);
    }
  };

  const listMoreMenuItems: MenuProps["items"] = [
    {
      key: "new-plan",
      icon: <PlusOutlined />,
      label: t("policy.list.newPlan"),
      onClick: () => setNewPlanOpen(true),
    },
    {
      key: "new-assignment",
      icon: <PlusOutlined />,
      label: t("policy.list.newAssignment"),
      disabled: accountChoiceOptions.length === 0,
      onClick: () => setNewAssignmentOpen(true),
    },
    { type: "divider" },
    {
      key: "impact",
      icon: <PartitionOutlined />,
      label: t("policy.workspace.actionImpact"),
      onClick: onOpenImpact,
    },
    {
      key: "changes",
      icon: <HistoryOutlined />,
      label: t("policy.workspace.actionChanges"),
      onClick: onOpenChanges,
    },
    {
      key: "library",
      icon: <DatabaseOutlined />,
      label: t("policy.workspace.actionLibrary"),
      onClick: () => onOpenLibrary("sets"),
    },
  ];

  const detailMoreMenuItems: MenuProps["items"] = [
    {
      key: "add",
      icon: <PlusOutlined />,
      label:
        resolvedScope?.kind === "global"
          ? t("policy.dag.addRoute")
          : t("policy.dag.addRule"),
      onClick: openAddPrimaryAction,
    },
    { type: "divider" },
    {
      key: "simulate",
      icon: <ExperimentOutlined />,
      label: t("policy.workspace.actionSimulate"),
      onClick: onOpenSimulate,
    },
    {
      key: "evidence",
      icon: <RadarChartOutlined />,
      label: t("policy.workspace.actionEvidence"),
      onClick: onOpenEvidence,
    },
    {
      key: "impact",
      icon: <PartitionOutlined />,
      label: t("policy.workspace.actionImpact"),
      onClick: onOpenImpact,
    },
    {
      key: "changes",
      icon: <HistoryOutlined />,
      label: t("policy.workspace.actionChanges"),
      onClick: onOpenChanges,
    },
    {
      key: "library",
      icon: <DatabaseOutlined />,
      label: t("policy.workspace.actionLibrary"),
      onClick: () => onOpenLibrary("sets"),
    },
  ];

  const listSection = (
    <section className="policy-panel" data-testid="policy-list-view">
      <div className="policy-panel-head" data-testid="policy-list-toolbar">
        <div>
          <Typography.Title level={5} style={{ margin: 0 }}>
            {t("policy.list.title")}
          </Typography.Title>
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            {t("policy.list.subtitle")}
          </Typography.Text>
        </div>
        {narrow ? (
          <Dropdown
            trigger={["click"]}
            placement="bottomRight"
            menu={{ items: listMoreMenuItems }}
          >
            <Button
              size="small"
              icon={<MoreOutlined />}
              data-testid="policy-list-more-actions-btn"
            >
              {t("policy.workspace.moreActions")}
            </Button>
          </Dropdown>
        ) : (
          <Space wrap size={8}>
            <Button
              size="small"
              icon={<PartitionOutlined />}
              onClick={onOpenImpact}
            >
              {t("policy.workspace.actionImpact")}
            </Button>
            <Button
              size="small"
              icon={<HistoryOutlined />}
              type={dirty ? "default" : "default"}
              onClick={onOpenChanges}
            >
              {t("policy.workspace.actionChanges")}
            </Button>
            <Button
              size="small"
              icon={<DatabaseOutlined />}
              onClick={() => onOpenLibrary("sets")}
            >
              {t("policy.workspace.actionLibrary")}
            </Button>
            <Button
              size="small"
              icon={<PlusOutlined />}
              onClick={() => setNewPlanOpen(true)}
            >
              {t("policy.list.newPlan")}
            </Button>
            <Button
              size="small"
              icon={<PlusOutlined />}
              disabled={accountChoiceOptions.length === 0}
              onClick={() => setNewAssignmentOpen(true)}
            >
              {t("policy.list.newAssignment")}
            </Button>
          </Space>
        )}
      </div>

      <div className="policy-panel-body">
        <Flex vertical gap={12}>
          <Flex justify="space-between" align="center" gap={10} wrap>
            <Segmented
              size="small"
              value={filter}
              onChange={(val) => setFilter(val as ListFilter)}
              options={[
                {
                  value: "all",
                  label: `${t("policy.list.filterAll")} (${policyEntries.length})`,
                },
                { value: "global", label: t("policy.list.filterGlobal") },
                { value: "plan", label: t("policy.list.filterPlan") },
                {
                  value: "assignment",
                  label: t("policy.list.filterAssignment"),
                },
              ]}
            />
            <Input.Search
              allowClear
              size="small"
              style={{ width: narrow ? "100%" : 260 }}
              placeholder={t("policy.list.searchPlaceholder")}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
          </Flex>

          {narrow ? (
            <Flex vertical gap={10} data-testid="policy-list-mobile">
              {filteredEntries.map((entry) => (
                <button
                  key={entry.key}
                  type="button"
                  className="policy-list-card"
                  data-testid={`policy-row-${entry.key}`}
                  onClick={() => handleOpenPolicy(entry.scope)}
                >
                  <Flex justify="space-between" align="center" gap={8}>
                    <Typography.Text strong>
                      {formatEntryTitle(entry, t)}
                    </Typography.Text>
                    <Tag style={{ marginInlineEnd: 0 }}>
                      {formatEntryKind(entry, t)}
                    </Tag>
                  </Flex>
                  <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                    {renderEntrySubtitle(entry)}
                  </Typography.Text>
                  <Flex justify="space-between" align="center" gap={8} wrap>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {renderDnsSummary(entry)}
                    </Typography.Text>
                    {renderSignals(entry)}
                  </Flex>
                </button>
              ))}
            </Flex>
          ) : (
            <Table<PolicyListEntry>
              size="middle"
              pagination={false}
              rowKey="key"
              dataSource={filteredEntries}
              rowClassName="policy-list-row"
              onRow={(entry) => ({
                tabIndex: 0,
                onClick: () => handleOpenPolicy(entry.scope),
                onKeyDown: (event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    handleOpenPolicy(entry.scope);
                  }
                },
                "data-testid": `policy-row-${entry.key}`,
              })}
              columns={[
                {
                  title: t("policy.list.colPolicy"),
                  key: "policy",
                  render: (_, entry) => (
                    <Flex vertical gap={2}>
                      <Space size={8}>
                        <BranchesOutlined />
                        <Typography.Text strong>
                          {formatEntryTitle(entry, t)}
                        </Typography.Text>
                      </Space>
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                        {renderEntrySubtitle(entry)}
                      </Typography.Text>
                    </Flex>
                  ),
                },
                {
                  title: t("policy.list.colKind"),
                  key: "kind",
                  width: 150,
                  render: (_, entry) => (
                    <Tag style={{ marginInlineEnd: 0 }}>
                      {formatEntryKind(entry, t)}
                    </Tag>
                  ),
                },
                {
                  title: t("policy.list.colSummary"),
                  key: "summary",
                  render: (_, entry) => (
                    <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                      {renderDnsSummary(entry)}
                    </Typography.Text>
                  ),
                },
                {
                  title: t("policy.list.colStatus"),
                  key: "status",
                  width: 190,
                  render: (_, entry) => renderSignals(entry),
                },
                {
                  title: t("policy.list.colAction"),
                  key: "action",
                  width: 120,
                  align: "right",
                  render: (_, entry) => (
                    <Button
                      size="small"
                      type="link"
                      icon={<RightOutlined />}
                      iconPlacement="end"
                      onClick={(event) => {
                        event.stopPropagation();
                        handleOpenPolicy(entry.scope);
                      }}
                    >
                      {t("policy.list.openDag")}
                    </Button>
                  ),
                },
              ]}
            />
          )}
        </Flex>
      </div>
    </section>
  );

  const detailSection = resolvedScope && projection && (
    <Flex vertical gap={12} data-testid="policy-detail-view">
      <section className="policy-panel">
        <div className="policy-detail-bar" data-testid="policy-detail-toolbar">
          {narrow ? (
            <Flex vertical gap={8} style={{ width: "100%" }}>
              <Flex align="center" gap={6} style={{ width: "100%" }}>
                <Button
                  size="small"
                  icon={<ArrowLeftOutlined />}
                  aria-label={t("policy.dag.backToList")}
                  data-testid="policy-back-to-list"
                  onClick={() => {
                    setSelectedNodeId(null);
                    onSelectScope(null);
                  }}
                />
                <Select
                  size="small"
                  aria-label={t("policy.dag.switchPolicyAria")}
                  style={{ flex: 1, minWidth: 0 }}
                  value={scopeKey(resolvedScope)}
                  options={policyEntries.map((entry) => ({
                    value: entry.key,
                    label:
                      entry.scope.kind === "global"
                        ? formatEntryTitle(entry, t)
                        : `${formatEntryTitle(entry, t)} · ${formatEntryKind(entry, t)}`,
                  }))}
                  onChange={(nextKey) => {
                    const found = policyEntries.find(
                      (item) => item.key === nextKey,
                    );
                    if (found) handleOpenPolicy(found.scope);
                  }}
                />
                <Dropdown
                  trigger={["click"]}
                  placement="bottomRight"
                  menu={{ items: detailMoreMenuItems }}
                >
                  <Button
                    size="small"
                    icon={<MoreOutlined />}
                    data-testid="policy-detail-more-actions-btn"
                  >
                    {t("policy.workspace.moreActions")}
                  </Button>
                </Dropdown>
              </Flex>
              <Segmented
                block
                size="small"
                aria-label={t("policy.dag.perspectiveAria")}
                data-testid="policy-perspective-switch"
                value={perspective}
                onChange={(val) => setPerspective(val as DagPerspective)}
                options={[
                  {
                    value: "client",
                    label: t("policy.dag.perspectiveClient"),
                  },
                  {
                    value: "gateway",
                    label: t("policy.dag.perspectiveGateway"),
                  },
                ]}
              />
            </Flex>
          ) : (
            <>
              <Space wrap size={8}>
                <Button
                  size="small"
                  icon={<ArrowLeftOutlined />}
                  data-testid="policy-back-to-list"
                  onClick={() => {
                    setSelectedNodeId(null);
                    onSelectScope(null);
                  }}
                >
                  {t("policy.dag.backToList")}
                </Button>
                <Select
                  size="small"
                  aria-label={t("policy.dag.switchPolicyAria")}
                  style={{ minWidth: 250 }}
                  value={scopeKey(resolvedScope)}
                  options={policyEntries.map((entry) => ({
                    value: entry.key,
                    label:
                      entry.scope.kind === "global"
                        ? formatEntryTitle(entry, t)
                        : `${formatEntryTitle(entry, t)} · ${formatEntryKind(entry, t)}`,
                  }))}
                  onChange={(nextKey) => {
                    const found = policyEntries.find(
                      (item) => item.key === nextKey,
                    );
                    if (found) handleOpenPolicy(found.scope);
                  }}
                />
                <Segmented
                  size="small"
                  aria-label={t("policy.dag.perspectiveAria")}
                  data-testid="policy-perspective-switch"
                  value={perspective}
                  onChange={(val) => setPerspective(val as DagPerspective)}
                  options={[
                    {
                      value: "client",
                      label: t("policy.dag.perspectiveClient"),
                    },
                    {
                      value: "gateway",
                      label: t("policy.dag.perspectiveGateway"),
                    },
                  ]}
                />
              </Space>

              <Space wrap size={6}>
                <Button
                  size="small"
                  type="primary"
                  ghost
                  icon={<PlusOutlined />}
                  data-testid={
                    resolvedScope.kind === "global"
                      ? "dag-add-route-btn"
                      : "dag-add-rule-btn"
                  }
                  onClick={openAddPrimaryAction}
                >
                  {resolvedScope.kind === "global"
                    ? t("policy.dag.addRoute")
                    : t("policy.dag.addRule")}
                </Button>
                <Button
                  size="small"
                  icon={<ExperimentOutlined />}
                  onClick={onOpenSimulate}
                >
                  {t("policy.workspace.actionSimulate")}
                </Button>
                <Button
                  size="small"
                  icon={<RadarChartOutlined />}
                  data-testid="dag-open-evidence-btn"
                  onClick={onOpenEvidence}
                >
                  {t("policy.workspace.actionEvidence")}
                </Button>
                <Button
                  size="small"
                  icon={<PartitionOutlined />}
                  onClick={onOpenImpact}
                >
                  {t("policy.workspace.actionImpact")}
                </Button>
                <Button
                  size="small"
                  icon={<HistoryOutlined />}
                  onClick={onOpenChanges}
                >
                  {t("policy.workspace.actionChanges")}
                </Button>
                <Button
                  size="small"
                  icon={<DatabaseOutlined />}
                  onClick={() => onOpenLibrary("sets")}
                >
                  {t("policy.workspace.actionLibrary")}
                </Button>
              </Space>
            </>
          )}
        </div>

        <div className="policy-derivation-strip" data-testid="dag-derivation-notice">
          <InfoCircleOutlined />
          <span>{t("policy.dag.derivationNotice")}</span>
        </div>

        <div className="policy-panel-body">
          <PolicyDagView
            projection={projection}
            selectedNodeId={selectedNodeId}
            onSelectNode={(clicked) => setSelectedNodeId(clicked.id)}
          />
        </div>
      </section>

      <PolicyNodeEditor
        doc={doc}
        projection={projection}
        node={selectedNode}
        showRaw={showRaw}
        deviceViews={deviceViews}
        onClose={() => setSelectedNodeId(null)}
        onSelectNodeById={(nodeId) => setSelectedNodeId(nodeId)}
        onDocChange={onDocChange}
        onSwitchScope={handleOpenPolicy}
        onJumpAccounts={onJumpAccounts}
      />
    </Flex>
  );

  return (
    <>
      {resolvedScope ? detailSection : listSection}

      <Modal
        title={t("policy.list.modalNewPlanTitle")}
        rootClassName={modalScopeClass}
        open={newPlanOpen}
        onCancel={() => setNewPlanOpen(false)}
        onOk={() => planForm.submit()}
        destroyOnHidden
      >
        <Form form={planForm} layout="vertical" onFinish={handleCreatePlan}>
          <Form.Item
            name="id"
            label={t("policy.list.planIdLabel")}
            rules={[{ required: true, whitespace: true }]}
          >
            <Input placeholder={t("policy.list.planIdPlaceholder")} />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        title={t("policy.list.modalNewAssignmentTitle")}
        rootClassName={modalScopeClass}
        open={newAssignmentOpen}
        onCancel={() => setNewAssignmentOpen(false)}
        onOk={() => assignmentForm.submit()}
        destroyOnHidden
      >
        <Form
          form={assignmentForm}
          layout="vertical"
          onFinish={handleCreateAssignment}
        >
          <Form.Item
            name="account"
            label={t("policy.list.assignmentAccountLabel")}
            rules={[{ required: true }]}
          >
            <Select options={accountChoiceOptions} />
          </Form.Item>
          <Form.Item
            name="plan"
            label={t("policy.list.assignmentPlanLabel")}
          >
            <Select
              allowClear
              options={(doc.plans ?? []).map((plan) => ({
                value: plan.id,
                label: plan.id,
              }))}
            />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        title={t("policy.dag.addRoute")}
        rootClassName={modalScopeClass}
        open={addRouteOpen}
        onCancel={() => setAddRouteOpen(false)}
        onOk={() => routeForm.submit()}
        destroyOnHidden
      >
        <Form form={routeForm} layout="vertical" onFinish={handleAddRoute}>
          <Form.Item
            name="set"
            label={t("policy.field.set")}
            rules={[{ required: true }]}
          >
            <Select
              options={doc.sets.map((item) => ({
                value: String(item.id ?? ""),
                label: String(item.id ?? ""),
              }))}
            />
          </Form.Item>
          <Form.Item
            name="group"
            label={t("policy.field.group")}
            rules={[{ required: true }]}
          >
            <Select
              options={doc.groups.map((item) => ({
                value: String(item.id ?? ""),
                label: String(item.id ?? ""),
              }))}
            />
          </Form.Item>
          <Form.Item
            name="transport"
            label={t("policy.field.transport")}
            rules={[{ required: true }]}
          >
            <Select
              options={[
                { value: "standard", label: "standard" },
                { value: "tcp", label: "tcp (IPv4-only + no-QUIC)" },
                { value: "fakeip", label: "fakeip" },
                { value: "fakeip-tcp", label: "fakeip-tcp" },
              ]}
            />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        title={t("policy.dag.addRule")}
        rootClassName={modalScopeClass}
        open={addRuleOpen}
        onCancel={() => setAddRuleOpen(false)}
        onOk={() => ruleForm.submit()}
        destroyOnHidden
      >
        <Form form={ruleForm} layout="vertical" onFinish={handleAddRule}>
          <Form.Item
            name="pattern"
            label="Pattern"
            rules={[{ required: true, whitespace: true }]}
          >
            <Input placeholder="example.org / 192.0.2.0/24" />
          </Form.Item>
          <Form.Item name="target" label={t("policy.field.target")}>
            <Select
              allowClear
              options={[
                { value: "local", label: t("policy.target.local") },
                { value: "gateway", label: t("policy.target.gateway") },
                { value: "reject", label: t("policy.target.reject") },
                { value: "direct", label: t("policy.target.direct") },
                ...doc.nodes.map((n) => ({
                  value: String(n.id ?? ""),
                  label: String(n.id ?? ""),
                })),
              ]}
            />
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
        </Form>
      </Modal>
    </>
  );
}
