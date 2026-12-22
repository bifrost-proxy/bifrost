import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Alert, Button, Flex, Grid, Space, Typography } from "antd";
import {
  BranchesOutlined,
  DownOutlined,
  ExclamationCircleOutlined,
  GlobalOutlined,
  RightOutlined,
  WarningOutlined,
} from "@ant-design/icons";
import { useI18n, type TranslationKey } from "../../i18n";
import type {
  DagDnsKey,
  DagEdge,
  DagNode,
  PolicyDagProjection,
} from "./dag";
import { RawSymbol, formatTargetLabel } from "./helpers";

const DEFAULT_VISIBLE_RULES = 6;

interface MeasuredEdge {
  edge: DagEdge;
  path: string;
  isDns: boolean;
}

interface PolicyDagViewProps {
  projection: PolicyDagProjection;
  selectedNodeId: string | null;
  onSelectNode: (node: DagNode) => void;
}

function localizeNodeTitle(
  node: DagNode,
  t: ReturnType<typeof useI18n>["t"],
): string {
  const ref = node.entityRef;
  switch (ref.kind) {
    case "global_entry":
      return t("policy.dag.entryGlobalTitle");
    case "plan_entry":
      return t("policy.dag.entryPlanTitle", { id: ref.planId });
    case "assignment_entry":
      return t("policy.dag.entryAssignmentTitle", {
        id: `${ref.protocol}/${ref.user}`,
      });
    case "dns":
      return t(`policy.dag.dnsName.${ref.dnsKey}` as TranslationKey);
    case "builtin_exit":
      return t("policy.dag.exitBuiltinTitle", {
        label: formatTargetLabel(ref.target, t),
      });
    case "inherit_global":
      return t("policy.dag.inheritGlobalTitle");
    case "gateway_continue":
      return t("policy.dag.gatewayContinueTitle");
    case "client_private_ip":
      return t("policy.dag.clientPrivateIpTitle");
    case "fallback":
      return t("policy.dag.fallbackTitle");
    default:
      return node.title;
  }
}

function nodeRawKey(node: DagNode): string | null {
  const ref = node.entityRef;
  switch (ref.kind) {
    case "route":
      return `routes[${ref.routeIndex}]`;
    case "plan_rule":
      return `plans.${ref.planId}[${ref.ruleIndex}]`;
    case "assignment_rule":
      return `assignments[${ref.ruleIndex}]`;
    case "group":
      return `groups.${ref.groupId}`;
    case "node":
      return `nodes.${ref.nodeId}`;
    case "dns":
      return `dns:${ref.dnsKey}`;
    case "builtin_exit":
      return `target=${ref.target}`;
    case "broken":
      return `missing:${ref.missingKind}:${ref.missingId}`;
    default:
      return null;
  }
}

export default function PolicyDagView({
  projection,
  selectedNodeId,
  onSelectNode,
}: PolicyDagViewProps) {
  const { t } = useI18n();
  const narrow = !Grid.useBreakpoint().md;
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const [expandedRules, setExpandedRules] = useState(false);
  const [showFallback, setShowFallback] = useState(true);
  const [measuredEdges, setMeasuredEdges] = useState<MeasuredEdge[]>([]);
  const [canvasSize, setCanvasSize] = useState({ width: 0, height: 0 });

  const primaryMatchNodes = useMemo(
    () => projection.matchNodes.filter((node) => !node.isFallback),
    [projection.matchNodes],
  );
  const fallbackMatchNodes = useMemo(
    () => projection.matchNodes.filter((node) => node.isFallback),
    [projection.matchNodes],
  );

  const hiddenRuleCount = Math.max(
    0,
    primaryMatchNodes.length - DEFAULT_VISIBLE_RULES,
  );
  const visiblePrimaryRules = useMemo(
    () =>
      expandedRules
        ? primaryMatchNodes
        : primaryMatchNodes.slice(0, DEFAULT_VISIBLE_RULES),
    [expandedRules, primaryMatchNodes],
  );

  const visibleMatchNodes = useMemo(
    () =>
      showFallback
        ? [...visiblePrimaryRules, ...fallbackMatchNodes]
        : visiblePrimaryRules,
    [fallbackMatchNodes, showFallback, visiblePrimaryRules],
  );

  const visibleExitNodes = useMemo(() => {
    if (showFallback) return projection.exitNodes;
    const fallbackExitIds = new Set(
      projection.edges
        .filter((edge) => edge.kind === "fallback")
        .map((edge) => edge.to),
    );
    const nonFallbackTargets = new Set(
      projection.edges
        .filter((edge) => edge.kind !== "fallback")
        .map((edge) => edge.to),
    );
    return projection.exitNodes.filter(
      (node) => !fallbackExitIds.has(node.id) || nonFallbackTargets.has(node.id),
    );
  }, [projection.edges, projection.exitNodes, showFallback]);

  const overlapRouteIndices = useMemo(() => {
    const indices = new Set<number>();
    for (const notice of projection.overlaps) {
      indices.add(notice.firstRouteIndex);
      indices.add(notice.secondRouteIndex);
    }
    return indices;
  }, [projection.overlaps]);

  const connectedEdgeSet = useMemo(() => {
    if (!selectedNodeId) return null;
    const connected = new Set<string>();
    for (const edge of projection.edges) {
      if (edge.from === selectedNodeId || edge.to === selectedNodeId) {
        connected.add(edge.id);
      }
    }
    return connected;
  }, [projection.edges, selectedNodeId]);

  const visibleNodeIdSet = useMemo(() => {
    const ids = new Set<string>([projection.entryNode.id]);
    visibleMatchNodes.forEach((node) => ids.add(node.id));
    projection.groupNodes.forEach((node) => ids.add(node.id));
    visibleExitNodes.forEach((node) => ids.add(node.id));
    projection.dnsNodes.forEach((node) => ids.add(node.id));
    return ids;
  }, [
    projection.dnsNodes,
    projection.entryNode.id,
    projection.groupNodes,
    visibleExitNodes,
    visibleMatchNodes,
  ]);

  const visibleEdges = useMemo(
    () =>
      projection.edges.filter(
        (edge) => visibleNodeIdSet.has(edge.from) && visibleNodeIdSet.has(edge.to),
      ),
    [projection.edges, visibleNodeIdSet],
  );

  const recomputePaths = useCallback(() => {
    const container = canvasRef.current;
    if (!container || narrow) {
      setMeasuredEdges((prev) => (prev.length === 0 ? prev : []));
      return;
    }
    const containerRect = container.getBoundingClientRect();
    const nodeRects = new Map<string, DOMRect>();
    const elements = container.querySelectorAll<HTMLElement>("[data-dag-node-id]");
    elements.forEach((element) => {
      const id = element.dataset.dagNodeId;
      if (id) {
        nodeRects.set(id, element.getBoundingClientRect());
      }
    });

    const nextEdges: MeasuredEdge[] = [];
    for (const edge of visibleEdges) {
      const fromRect = nodeRects.get(edge.from);
      const toRect = nodeRects.get(edge.to);
      if (!fromRect || !toRect) continue;

      const isDns = edge.kind === "dns";
      if (isDns) {
        const startX = fromRect.left + fromRect.width * 0.5 - containerRect.left;
        const startY = fromRect.bottom - containerRect.top;
        const endX = toRect.left + toRect.width * 0.5 - containerRect.left;
        const endY = toRect.top - containerRect.top;
        const midY = startY + Math.max(24, (endY - startY) * 0.52);
        const path = `M ${startX.toFixed(1)} ${startY.toFixed(1)} C ${startX.toFixed(1)} ${midY.toFixed(1)}, ${endX.toFixed(1)} ${midY.toFixed(1)}, ${endX.toFixed(1)} ${endY.toFixed(1)}`;
        nextEdges.push({ edge, path, isDns: true });
      } else {
        const startX = fromRect.right - containerRect.left;
        const startY = fromRect.top + fromRect.height * 0.5 - containerRect.top;
        const endX = toRect.left - containerRect.left;
        const endY = toRect.top + toRect.height * 0.5 - containerRect.top;
        const deltaX = Math.max(28, (endX - startX) * 0.48);
        const path = `M ${startX.toFixed(1)} ${startY.toFixed(1)} C ${(startX + deltaX).toFixed(1)} ${startY.toFixed(1)}, ${(endX - deltaX).toFixed(1)} ${endY.toFixed(1)}, ${endX.toFixed(1)} ${endY.toFixed(1)}`;
        nextEdges.push({ edge, path, isDns: false });
      }
    }

    const nextWidth = Math.ceil(containerRect.width);
    const nextHeight = Math.ceil(containerRect.height);
    setCanvasSize((prev) =>
      prev.width === nextWidth && prev.height === nextHeight
        ? prev
        : { width: nextWidth, height: nextHeight },
    );
    setMeasuredEdges((prev) => {
      if (
        prev.length === nextEdges.length &&
        prev.every(
          (item, index) =>
            item.edge.id === nextEdges[index].edge.id &&
            item.path === nextEdges[index].path,
        )
      ) {
        return prev;
      }
      return nextEdges;
    });
  }, [narrow, visibleEdges]);

  useLayoutEffect(() => {
    recomputePaths();
  }, [recomputePaths, projection, expandedRules, showFallback, selectedNodeId]);

  useEffect(() => {
    const container = canvasRef.current;
    if (!container || narrow) return;
    let frameId = 0;
    const schedule = () => {
      cancelAnimationFrame(frameId);
      frameId = requestAnimationFrame(() => recomputePaths());
    };
    const observer = new ResizeObserver(schedule);
    observer.observe(container);
    window.addEventListener("resize", schedule);
    return () => {
      cancelAnimationFrame(frameId);
      observer.disconnect();
      window.removeEventListener("resize", schedule);
    };
  }, [narrow, recomputePaths]);

  const renderNodeCard = (node: DagNode) => {
    const isSelected = selectedNodeId === node.id;
    const hasDiverge =
      node.entityRef.kind === "route" &&
      overlapRouteIndices.has(node.entityRef.routeIndex);
    const title = localizeNodeTitle(node, t);
    const rawKey = nodeRawKey(node);
    const subtitle =
      node.entityRef.kind === "global_entry" && node.subtitle.startsWith("auto:")
        ? t("policy.list.accountsBound", {
            count: Number(node.subtitle.slice(5)) || 0,
          })
        : node.entityRef.kind === "client_private_ip"
          ? t("policy.dag.clientPrivateIpSubtitle")
        : node.subtitle;

    return (
      <button
        key={node.id}
        type="button"
        data-dag-node-id={node.id}
        data-testid={`dag-node-${node.id}`}
        aria-pressed={isSelected}
        onClick={() => onSelectNode(node)}
        className={[
          "policy-dag-node",
          `is-tone-${node.tone}`,
          node.broken ? "is-broken" : "",
          node.isFallback ? "is-fallback" : "",
          isSelected ? "is-selected" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      >
        <div className="policy-dag-node-head">
          {typeof node.rank === "number" && (
            <span className="policy-dag-rank">#{node.rank}</span>
          )}
          <span className="policy-dag-node-title">{title}</span>
        </div>
        <div className="policy-dag-node-sub">
          <span>{subtitle}</span>
          {rawKey && <RawSymbol value={rawKey} />}
        </div>
        {(node.broken || hasDiverge || node.isFallback) && (
          <div className="policy-dag-node-flags">
            {node.broken && (
              <span className="policy-pill policy-pill-danger">
                <ExclamationCircleOutlined />
                <span>{t("policy.dag.nodeBrokenTag")}</span>
              </span>
            )}
            {hasDiverge && (
              <span className="policy-pill policy-pill-amber">
                <WarningOutlined />
                <span>{t("policy.dag.nodeDivergeTag")}</span>
              </span>
            )}
            {node.isFallback && (
              <span className="policy-pill policy-pill-neutral">
                <span>{t("policy.dag.nodeFallbackTag")}</span>
              </span>
            )}
          </div>
        )}
      </button>
    );
  };

  const dnsOrderLabel = projection.dnsPrecedenceOrder
    .map((dnsKey: DagDnsKey) =>
      t(`policy.dag.dnsName.${dnsKey}` as TranslationKey),
    )
    .join(" → ");

  const hasGroups = projection.groupNodes.length > 0;

  return (
    <Flex vertical gap={12} data-testid="policy-dag-view">
      {projection.gateShortCircuit && (
        <Alert
          type="warning"
          showIcon
          data-testid="dag-gate-alert"
          title={t("policy.dag.gateTitle", {
            target: formatTargetLabel(projection.gateShortCircuit.target, t),
          })}
          description={t("policy.dag.gateDesc")}
        />
      )}

      {projection.brokenRefs.length > 0 && (
        <Alert
          type="error"
          showIcon
          data-testid="dag-broken-alert"
          title={t("policy.dag.brokenTitle", {
            count: projection.brokenRefs.length,
          })}
          description={t("policy.dag.brokenDesc")}
        />
      )}

      {projection.overlaps.length > 0 && (
        <Alert
          type="warning"
          showIcon
          data-testid="dag-overlap-alert"
          title={t("policy.dag.overlapTitle", {
            count: projection.overlaps.length,
          })}
          description={
            <Flex vertical gap={4}>
              {projection.overlaps.map((notice) => (
                <div key={notice.id} style={{ fontSize: 12.5 }}>
                  {t("policy.dag.overlapRow", {
                    pattern: notice.pattern,
                    gateway: notice.gatewaySummary,
                    client: notice.clientSummary,
                  })}
                </div>
              ))}
            </Flex>
          }
        />
      )}

      {projection.isEmpty && (
        <Alert
          type="info"
          showIcon
          data-testid="dag-empty-alert"
          title={t("policy.dag.emptyTitle")}
          description={t("policy.dag.emptyDesc")}
        />
      )}

      <div className="policy-dag-legend" data-testid="dag-semantic-legend">
        <span className="policy-dag-legend-item">
          <span className="policy-dag-swatch-main" aria-hidden="true" />
          <span>{t("policy.dag.legendMainFlow")}</span>
        </span>
        <span className="policy-dag-legend-item">
          <span className="policy-dag-swatch-ref" aria-hidden="true" />
          <span>{t("policy.dag.legendConfigRef")}</span>
        </span>
        <span className="policy-dag-legend-item">
          <span className="policy-dag-swatch-dns" aria-hidden="true" />
          <span>{t("policy.dag.legendDnsSide")}</span>
        </span>
        <span className="policy-dag-legend-note">
          {t("policy.dag.legendNotObserved")}
        </span>
      </div>

      {narrow ? (
        <Flex vertical gap={12} data-testid="policy-dag-mobile-list">
          <section className="policy-dag-mobile-group">
            <div className="policy-dag-col-header">
              <BranchesOutlined />
              <span>{t("policy.dag.mobileGroupEntry")}</span>
            </div>
            {renderNodeCard(projection.entryNode)}
          </section>

          <section className="policy-dag-mobile-group">
            <Flex justify="space-between" align="center" gap={8} wrap>
              <div className="policy-dag-col-header">
                <span>
                  {t("policy.dag.mobileGroupRules")} ({primaryMatchNodes.length})
                </span>
              </div>
              {fallbackMatchNodes.length > 0 && (
                <Button
                  size="small"
                  type="link"
                  onClick={() => setShowFallback((prev) => !prev)}
                >
                  {showFallback
                    ? t("policy.dag.toggleFallbackHide")
                    : t("policy.dag.toggleFallbackShow")}
                </Button>
              )}
            </Flex>
            <Flex vertical gap={8}>
              {visibleMatchNodes.map((node) => renderNodeCard(node))}
              {hiddenRuleCount > 0 && (
                <Button
                  size="small"
                  type="dashed"
                  icon={expandedRules ? <DownOutlined /> : <RightOutlined />}
                  onClick={() => setExpandedRules((prev) => !prev)}
                >
                  {expandedRules
                    ? t("policy.dag.collapseRules", { hidden: hiddenRuleCount })
                    : t("policy.dag.expandRules", {
                        total: primaryMatchNodes.length,
                        hidden: hiddenRuleCount,
                      })}
                </Button>
              )}
            </Flex>
          </section>

          <section
            className="policy-dag-mobile-group policy-dag-dns-box"
            data-testid="policy-dag-dns-branch"
            data-dns-serial="false"
          >
            <div className="policy-dag-col-header">
              <GlobalOutlined />
              <span>{t("policy.dag.mobileGroupDns")}</span>
            </div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {t("policy.dag.dnsBranchSubtitle")}
            </Typography.Text>
            {projection.ipBypassedCount > 0 && (
              <div>
                <span className="policy-pill policy-pill-neutral">
                  {t("policy.dag.dnsBypassBadge", {
                    count: projection.ipBypassedCount,
                  })}
                </span>
              </div>
            )}
            {projection.dnsNodes.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                {projection.perspective === "gateway"
                  ? t("policy.dag.dnsEmptyGateway")
                  : t("policy.dag.dnsEmpty")}
              </Typography.Text>
            ) : (
              <Flex vertical gap={8}>
                {projection.dnsNodes.map((node) => renderNodeCard(node))}
              </Flex>
            )}
          </section>

          {hasGroups && (
            <section className="policy-dag-mobile-group">
              <div className="policy-dag-col-header">
                <span>
                  {t("policy.dag.mobileGroupGroups")} (
                  {projection.groupNodes.length})
                </span>
              </div>
              <Flex vertical gap={8}>
                {projection.groupNodes.map((node) => renderNodeCard(node))}
              </Flex>
            </section>
          )}

          <section className="policy-dag-mobile-group">
            <div className="policy-dag-col-header">
              <span>
                {t("policy.dag.mobileGroupExits")} ({visibleExitNodes.length})
              </span>
            </div>
            <Flex vertical gap={8}>
              {visibleExitNodes.map((node) => renderNodeCard(node))}
            </Flex>
          </section>
        </Flex>
      ) : (
        <div className="policy-dag-canvas" ref={canvasRef}>
          <svg
            className="policy-dag-svg"
            width={canvasSize.width}
            height={canvasSize.height}
            aria-hidden="true"
          >
            <defs>
              <marker
                id="policy-dag-arrow-main"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path
                  d="M 0 1 L 8 4 L 0 7 z"
                  className="policy-dag-marker-main"
                />
              </marker>
              <marker
                id="policy-dag-arrow-ref"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path
                  d="M 0 1 L 8 4 L 0 7 z"
                  className="policy-dag-marker-ref"
                />
              </marker>
              <marker
                id="policy-dag-arrow-dns"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path
                  d="M 0 1 L 8 4 L 0 7 z"
                  className="policy-dag-marker-dns"
                />
              </marker>
              <marker
                id="policy-dag-arrow-active"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path
                  d="M 0 1 L 8 4 L 0 7 z"
                  className="policy-dag-marker-active"
                />
              </marker>
              <marker
                id="policy-dag-arrow-broken"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path
                  d="M 0 1 L 8 4 L 0 7 z"
                  className="policy-dag-marker-broken"
                />
              </marker>
            </defs>
            {measuredEdges.map(({ edge, path, isDns }) => {
              const isActive = connectedEdgeSet?.has(edge.id) ?? false;
              const isDimmed = Boolean(connectedEdgeSet && !isActive);
              const isBroken = edge.kind === "broken";
              const isMain = edge.kind === "route" && !edge.dashed;
              const isRef =
                !isBroken &&
                !isDns &&
                !isMain;
              const markerEnd = isBroken
                ? "url(#policy-dag-arrow-broken)"
                : isActive
                  ? "url(#policy-dag-arrow-active)"
                  : isDns
                    ? "url(#policy-dag-arrow-dns)"
                    : isMain
                      ? "url(#policy-dag-arrow-main)"
                      : "url(#policy-dag-arrow-ref)";
              return (
                <path
                  key={edge.id}
                  d={path}
                  fill="none"
                  markerEnd={markerEnd}
                  data-edge-kind={edge.kind}
                  data-edge-from={edge.from}
                  data-edge-to={edge.to}
                  className={[
                    "policy-dag-edge",
                    `is-${edge.kind}`,
                    isMain ? "is-main" : "",
                    isRef ? "is-ref" : "",
                    isDns ? "is-dns" : "",
                    edge.dashed ? "is-dashed" : "",
                    isActive ? "is-active" : "",
                    isDimmed ? "is-dimmed" : "",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                />
              );
            })}
          </svg>

          <div
            data-testid="policy-dag-main-spine"
            className={`policy-dag-columns${hasGroups ? " has-groups" : " no-groups"}`}
          >
            <div className="policy-dag-column">
              <div className="policy-dag-col-header">
                <span>{t("policy.dag.colEntry")}</span>
              </div>
              <div className="policy-dag-col-nodes">
                {renderNodeCard(projection.entryNode)}
              </div>
            </div>

            <div className="policy-dag-column">
              <Flex justify="space-between" align="center" gap={6} wrap>
                <div className="policy-dag-col-header">
                  <span>
                    {t("policy.dag.colMatch")} ({primaryMatchNodes.length})
                  </span>
                </div>
                {fallbackMatchNodes.length > 0 && (
                  <Button
                    size="small"
                    type="link"
                    style={{ paddingInline: 0, height: "auto" }}
                    data-testid="dag-toggle-fallback"
                    onClick={() => setShowFallback((prev) => !prev)}
                  >
                    {showFallback
                      ? t("policy.dag.toggleFallbackHide")
                      : t("policy.dag.toggleFallbackShow")}
                  </Button>
                )}
              </Flex>
              <div className="policy-dag-col-nodes">
                {visibleMatchNodes.map((node) => renderNodeCard(node))}
                {hiddenRuleCount > 0 && (
                  <Button
                    size="small"
                    type="dashed"
                    data-testid="dag-toggle-dense-rules"
                    icon={expandedRules ? <DownOutlined /> : <RightOutlined />}
                    onClick={() => setExpandedRules((prev) => !prev)}
                  >
                    {expandedRules
                      ? t("policy.dag.collapseRules", {
                          hidden: hiddenRuleCount,
                        })
                      : t("policy.dag.expandRules", {
                          total: primaryMatchNodes.length,
                          hidden: hiddenRuleCount,
                        })}
                  </Button>
                )}
              </div>
            </div>

            {hasGroups && (
              <div className="policy-dag-column">
                <div className="policy-dag-col-header">
                  <span>
                    {t("policy.dag.colGroup")} ({projection.groupNodes.length})
                  </span>
                </div>
                <div className="policy-dag-col-nodes">
                  {projection.groupNodes.map((node) => renderNodeCard(node))}
                </div>
              </div>
            )}

            <div className="policy-dag-column">
              <div className="policy-dag-col-header">
                <span>
                  {t("policy.dag.colExit")} ({visibleExitNodes.length})
                </span>
              </div>
              <div className="policy-dag-col-nodes">
                {visibleExitNodes.map((node) => renderNodeCard(node))}
              </div>
            </div>
          </div>

          <section
            className="policy-dag-dns-branch"
            data-testid="policy-dag-dns-branch"
            data-dns-serial="false"
            aria-label={t("policy.dag.dnsBranchTitle")}
          >
            <Flex
              justify="space-between"
              align="center"
              gap={8}
              wrap
              className="policy-dag-dns-head"
            >
              <Space size={8} wrap>
                <GlobalOutlined />
                <strong>{t("policy.dag.dnsBranchTitle")}</strong>
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {t("policy.dag.dnsBranchSubtitle")}
                </Typography.Text>
              </Space>
              <Space size={8} wrap>
                {projection.ipBypassedCount > 0 && (
                  <span
                    className="policy-pill policy-pill-neutral"
                    data-testid="dag-ip-bypass-badge"
                  >
                    {t("policy.dag.dnsBypassBadge", {
                      count: projection.ipBypassedCount,
                    })}
                  </span>
                )}
                {dnsOrderLabel && (
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {t("policy.dag.dnsPrecedence", { order: dnsOrderLabel })}
                  </Typography.Text>
                )}
              </Space>
            </Flex>

            {projection.dnsNodes.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                {projection.perspective === "gateway"
                  ? t("policy.dag.dnsEmptyGateway")
                  : t("policy.dag.dnsEmpty")}
              </Typography.Text>
            ) : (
              <div className="policy-dag-dns-row">
                {projection.dnsNodes.map((node) => renderNodeCard(node))}
              </div>
            )}
          </section>
        </div>
      )}

      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        {t("policy.dag.clickToEditHint")}
      </Typography.Text>
    </Flex>
  );
}
