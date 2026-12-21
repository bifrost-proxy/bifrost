import {
  useState,
  useRef,
  useEffect,
  useLayoutEffect,
  useCallback,
  useMemo,
  type CSSProperties,
} from "react";
import { theme, Badge, Tooltip, Button, message } from "antd";
import { useLocation } from "react-router-dom";
import {
  ThunderboltOutlined,
  TeamOutlined,
  WarningOutlined,
  CodeOutlined,
  CopyOutlined,
  CheckOutlined,
} from "@ant-design/icons";
import { getActiveSummary, type ActiveRuleItem, type VariableConflict } from "../../api/rules";
import RuleEffectivenessCode from "../../components/RuleEffectivenessCode";
import { useRulesStore } from "../../stores/useRulesStore";
import { copyToClipboard } from "../../utils/clipboard";
import { useI18n } from "../../i18n";
import { useViewportState } from "../../components/Layout/viewportManager";
import {
  useCompactIsland,
  useMobileNavigation,
} from "../../components/Layout/mobileLayout";
import {
  clampIslandPosition,
  computeIslandBounds,
  resolveIslandGeometry,
  type IslandPosition,
} from "./islandLayout";

interface Props {
  onNavigateRule: (name: string, groupId: string | null) => void;
  defaultTop?: number;
}

const DRAG_THRESHOLD = 4;

export default function RulesDynamicIsland({ onNavigateRule, defaultTop }: Props) {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const location = useLocation();
  const viewport = useViewportState();
  const compact = useCompactIsland();
  const mobileNav = useMobileNavigation();
  const [expanded, setExpanded] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [position, setPosition] = useState<IslandPosition | null>(null);
  const [activeRules, setActiveRules] = useState<ActiveRuleItem[]>([]);
  const [variableConflicts, setVariableConflicts] = useState<VariableConflict[]>([]);
  const [mergedContent, setMergedContent] = useState("");
  const [showMerged, setShowMerged] = useState(false);
  const [copiedMergedContent, setCopiedMergedContent] = useState<string | null>(null);
  const [bottomBarHeight, setBottomBarHeight] = useState(0);
  const [triggerSize, setTriggerSize] = useState<{ width: number; height: number }>(
    () => (compact ? { width: 36, height: 30 } : { width: 160, height: 34 }),
  );
  const containerRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLDivElement>(null);
  const copiedTimerRef = useRef<number | null>(null);
  const dragRef = useRef({
    pointerId: -1,
    startX: 0,
    startY: 0,
    startPosX: 0,
    startPosY: 0,
    hasMoved: false,
  });

  const rules = useRulesStore((s) => s.rules);
  const requestIdRef = useRef(0);

  const avoidReplayBar =
    location.pathname === "/replay" || location.pathname.startsWith("/replay/");

  useLayoutEffect(() => {
    if (!mobileNav) {
      setBottomBarHeight(0);
      return;
    }
    const navElement = document.querySelector<HTMLElement>(
      '[data-testid="mobile-nav"]',
    );
    const measure = () => {
      const el =
        navElement && document.body.contains(navElement)
          ? navElement
          : document.querySelector<HTMLElement>('[data-testid="mobile-nav"]');
      const fallbackHeight =
        (viewport.layoutHeight > 0 && viewport.layoutHeight <= 500 ? 52 : 60) +
        viewport.effectiveSafeArea.bottom;
      const nextHeight = el
        ? Math.round(el.getBoundingClientRect().height)
        : Math.round(fallbackHeight);
      setBottomBarHeight((prev) => (prev === nextHeight ? prev : nextHeight));
    };
    measure();
    if (typeof ResizeObserver === "undefined" || !navElement) {
      return;
    }
    const observer = new ResizeObserver(measure);
    observer.observe(navElement);
    return () => observer.disconnect();
  }, [
    mobileNav,
    viewport.effectiveSafeArea.bottom,
    viewport.keyboardOpen,
    viewport.layoutHeight,
    viewport.visibleHeight,
    viewport.visibleWidth,
  ]);

  useLayoutEffect(() => {
    const el = triggerRef.current;
    if (!el) return;
    const measure = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      setTriggerSize((prev) =>
        Math.abs(prev.width - rect.width) < 0.5 &&
        Math.abs(prev.height - rect.height) < 0.5
          ? prev
          : { width: rect.width, height: rect.height },
      );
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [compact, expanded, activeRules.length, variableConflicts.length]);

  const topOffset = defaultTop ?? (compact ? 6 : 14);
  const bounds = useMemo(
    () =>
      computeIslandBounds({
        viewport,
        bottomBarHeight,
        topOffset,
      }),
    [viewport, bottomBarHeight, topOffset],
  );

  const effectiveTriggerWidth = compact ? 36 : triggerSize.width;
  const effectiveTriggerHeight = compact ? 30 : triggerSize.height;

  const geometry = useMemo(
    () =>
      resolveIslandGeometry({
        bounds,
        triggerWidth: effectiveTriggerWidth,
        triggerHeight: effectiveTriggerHeight,
        position,
        compact,
        avoidReplayBar,
      }),
    [
      bounds,
      effectiveTriggerWidth,
      effectiveTriggerHeight,
      position,
      compact,
      avoidReplayBar,
    ],
  );

  const refreshActiveRules = useCallback(() => {
    const id = ++requestIdRef.current;
    getActiveSummary()
      .then((resp) => {
        if (id === requestIdRef.current) {
          setActiveRules(resp.rules);
          setVariableConflicts(resp.variable_conflicts ?? []);
          setMergedContent(resp.merged_content ?? "");
        }
      })
      .catch(() => {
        if (id === requestIdRef.current) {
          setActiveRules([]);
          setVariableConflicts([]);
          setMergedContent("");
        }
      });
  }, []);

  useEffect(() => {
    refreshActiveRules();
  }, [rules, refreshActiveRules]);

  const mergedCopied = copiedMergedContent === mergedContent && mergedContent.trim() !== "";

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (!expanded) return;
    const handler = (event: PointerEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setExpanded(false);
      }
    };
    document.addEventListener("pointerdown", handler);
    return () => document.removeEventListener("pointerdown", handler);
  }, [expanded]);

  useEffect(() => {
    if (!dragging) return;
    const cancelActiveDrag = () => {
      const trigger = triggerRef.current;
      if (
        trigger &&
        dragRef.current.pointerId >= 0 &&
        trigger.hasPointerCapture?.(dragRef.current.pointerId)
      ) {
        try {
          trigger.releasePointerCapture(dragRef.current.pointerId);
        } catch {
          // Ignore release failures when capture is already lost.
        }
      }
      dragRef.current.pointerId = -1;
      dragRef.current.hasMoved = false;
      setDragging(false);
    };
    const handleVisibilityChange = () => {
      if (document.hidden) {
        cancelActiveDrag();
      }
    };
    window.addEventListener("blur", cancelActiveDrag);
    document.addEventListener("visibilitychange", handleVisibilityChange);
    return () => {
      window.removeEventListener("blur", cancelActiveDrag);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, [dragging]);

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0) || !containerRef.current) {
      return;
    }
    const rect = containerRef.current.getBoundingClientRect();
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // Synthetic PointerEvents in tests may not have an active browser pointer.
    }
    dragRef.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      startPosX: rect.left,
      startPosY: rect.top,
      hasMoved: false,
    };
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (
      !e.isPrimary ||
      dragRef.current.pointerId !== e.pointerId
    ) {
      return;
    }
    const drag = dragRef.current;
    const dx = e.clientX - drag.startX;
    const dy = e.clientY - drag.startY;
    if (
      !drag.hasMoved &&
      Math.abs(dx) < DRAG_THRESHOLD &&
      Math.abs(dy) < DRAG_THRESHOLD
    ) return;
    drag.hasMoved = true;
    setDragging(true);
    setPosition(
      clampIslandPosition(
        {
          x: drag.startPosX + dx,
          y: drag.startPosY + dy,
        },
        bounds,
        effectiveTriggerWidth,
        effectiveTriggerHeight,
      ),
    );
  };

  const resetDragState = useCallback((target?: EventTarget | null, pointerId?: number) => {
    if (
      target instanceof HTMLElement &&
      typeof pointerId === "number" &&
      pointerId >= 0 &&
      target.hasPointerCapture?.(pointerId)
    ) {
      try {
        target.releasePointerCapture(pointerId);
      } catch {
        // Ignore release errors when pointer capture was already revoked.
      }
    }
    dragRef.current.pointerId = -1;
    dragRef.current.hasMoved = false;
    setDragging(false);
  }, []);

  const handleCopyMergedRules = useCallback(async (e: React.MouseEvent) => {
    e.stopPropagation();
    const text = mergedContent.trim();
    if (!text) return;
    const ok = await copyToClipboard(text);
    if (ok) {
      setCopiedMergedContent(mergedContent);
      message.success(t("rules.island.mergedCopied"));
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
      }
      copiedTimerRef.current = window.setTimeout(() => {
        setCopiedMergedContent(null);
        copiedTimerRef.current = null;
      }, 1600);
    } else {
      message.error(t("rules.island.mergedCopyFailed"));
    }
  }, [mergedContent, t]);

  const useExplicitCoords = compact || position !== null;
  const positionStyle = {
    "--island-top": defaultTop === undefined ? undefined : defaultTop + "px",
    "--island-x": useExplicitCoords ? `${geometry.x}px` : undefined,
    "--island-y": `${geometry.y}px`,
  } as CSSProperties;
  const panelOpensUp = geometry.openUp;
  const useFixedPanel = compact || position !== null || viewport.keyboardOpen || viewport.top > 0;
  const panelPositionStyle: CSSProperties = useFixedPanel
    ? {
        top: `${geometry.panelTop}px`,
        left: `${geometry.panelLeft}px`,
        width: compact ? `${geometry.panelWidth}px` : "max-content",
        minWidth: compact ? 0 : `${Math.min(360, geometry.panelWidth)}px`,
        maxWidth: `${geometry.panelWidth}px`,
        maxHeight: `${Math.max(0, Math.floor(geometry.panelMaxHeight))}px`,
      }
    : {
        maxHeight: `${Math.max(0, Math.floor(geometry.panelMaxHeight))}px`,
      };

  const ownRules = activeRules.filter((r) => !r.group_id);
  const groupRulesMap = new Map<string, { groupName: string; groupId: string; rules: ActiveRuleItem[] }>();
  for (const r of activeRules) {
    if (r.group_id) {
      if (!groupRulesMap.has(r.group_id)) {
        groupRulesMap.set(r.group_id, {
          groupName: r.group_name ?? r.group_id,
          groupId: r.group_id,
          rules: [],
        });
      }
      groupRulesMap.get(r.group_id)!.rules.push(r);
    }
  }

  if (activeRules.length === 0 && variableConflicts.length === 0) {
    return null;
  }

  return (
    <div
      ref={containerRef}
      className="rules-island"
      data-dragged={position !== null}
      data-dragging={dragging}
      style={positionStyle}
    >
      <div
        ref={triggerRef}
        data-testid="rules-dynamic-island-trigger"
        role="button"
        tabIndex={0}
        aria-label={[
          t("rules.island.activeCount", { count: activeRules.length }),
          variableConflicts.length > 0 && t("rules.island.variableConflicts"),
        ].filter(Boolean).join(", ")}
        aria-expanded={expanded}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setExpanded((v) => !v);
          }
        }}
        className="rules-island-trigger"
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={(e) => {
          if (
            e.isPrimary &&
            dragRef.current.pointerId === e.pointerId
          ) {
            const moved = dragRef.current.hasMoved;
            resetDragState(e.currentTarget, e.pointerId);
            if (!moved) {
              setExpanded((v) => !v);
            }
          }
        }}
        onPointerCancel={(e) => resetDragState(e.currentTarget, e.pointerId)}
        onLostPointerCapture={(e) => resetDragState(e.currentTarget, e.pointerId)}
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: 8,
          borderRadius: expanded ? 16 : 20,
          backgroundColor: token.colorBgElevated,
          border: `1px solid ${token.colorBorderSecondary}`,
          boxShadow: expanded
            ? token.boxShadowSecondary
            : "0 1px 3px rgba(0,0,0,0.08)",
          cursor: dragging ? "grabbing" : "grab",
          touchAction: "none",
          transition: dragging
            ? "none"
            : "all 0.3s cubic-bezier(0.4, 0, 0.2, 1)",
          userSelect: "none",
        }}
      >
        <Badge
          count={activeRules.length}
          className="rules-island-badge"
          size="small"
          color={
            activeRules.length > 0
              ? token.colorSuccess
              : token.colorTextDisabled
          }
          overflowCount={99}
        >
          <ThunderboltOutlined
            style={{
              fontSize: 14,
              color:
                activeRules.length > 0
                  ? token.colorSuccess
                  : token.colorTextDisabled,
            }}
          />
        </Badge>
        <span
          className="rules-island-label"
          style={{
            fontSize: 13,
            fontWeight: 500,
            color: token.colorText,
          }}
        >
          {t("rules.island.activeCount", { count: activeRules.length })}
        </span>
        {variableConflicts.length > 0 && (
          <Tooltip
            title={t(
              variableConflicts.length > 1
                ? "rules.island.variableConflictOther"
                : "rules.island.variableConflictOne",
              { count: variableConflicts.length },
            )}
          >
            <WarningOutlined
              className="rules-island-warning"
              style={{
                fontSize: 13,
                color: token.colorWarning,
              }}
            />
          </Tooltip>
        )}
      </div>

      {expanded && (activeRules.length > 0 || variableConflicts.length > 0) && (
        <div
          className="rules-island-panel"
          data-up={panelOpensUp}
          data-positioned={useFixedPanel}
          style={{
            ...panelPositionStyle,
            overflowY: "auto",
            backgroundColor: token.colorBgElevated,
            border: `1px solid ${token.colorBorderSecondary}`,
            borderRadius: 12,
            boxShadow: token.boxShadowSecondary,
            padding: "4px 0",
            animation: "islandFadeIn 0.2s ease",
          }}
          data-testid="rules-dynamic-island-panel"
        >
          <div className="rules-island-summary" style={{ color: token.colorText }}>
            {t("rules.island.activeCount", { count: activeRules.length })}
          </div>
          {variableConflicts.length > 0 && (
            <div
              style={{
                margin: "6px 12px 4px",
                padding: "8px 12px",
                borderRadius: 8,
                backgroundColor: token.colorWarningBg,
                border: `1px solid ${token.colorWarningBorder}`,
              }}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  fontSize: 12,
                  fontWeight: 600,
                  color: token.colorWarning,
                  marginBottom: 4,
                }}
              >
                <WarningOutlined style={{ fontSize: 12 }} />
                {t("rules.island.variableConflicts")}
              </div>
              {variableConflicts.map((conflict) => (
                <div key={conflict.variable_name} style={{ marginTop: 4 }}>
                  <div
                    style={{
                      fontSize: 12,
                      fontWeight: 500,
                      color: token.colorText,
                      fontFamily: "monospace",
                    }}
                  >
                    {`{${conflict.variable_name}}`}
                  </div>
                  {conflict.definitions.map((def, idx) => (
                    <div
                      key={idx}
                      style={{
                        fontSize: 11,
                        color: token.colorTextSecondary,
                        paddingLeft: 8,
                        whiteSpace: "nowrap",
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                      }}
                    >
                      <span style={{ fontWeight: 500 }}>{def.rule_name}</span>
                      {": "}
                      <span style={{ fontFamily: "monospace", fontSize: 10 }}>
                        {def.value_preview}
                      </span>
                    </div>
                  ))}
                </div>
              ))}
            </div>
          )}
          {ownRules.length > 0 && (
            <>
              <div
                style={{
                  padding: "6px 16px 2px",
                  fontSize: 11,
                  fontWeight: 600,
                  color: token.colorTextDescription,
                  textTransform: "uppercase",
                  letterSpacing: 0.5,
                }}
              >
                {t("rules.list.myRules")}
              </div>
              {ownRules.map((rule) => (
                <RuleRow
                  key={`own-${rule.name}`}
                  rule={rule}
                  token={token}
                  onClick={() => {
                    setExpanded(false);
                    onNavigateRule(rule.name, null);
                  }}
                />
              ))}
            </>
          )}
          {[...groupRulesMap.values()].map((group) => (
            <div key={group.groupId}>
              <div
                style={{
                  padding: "8px 16px 2px",
                  fontSize: 11,
                  fontWeight: 600,
                  color: token.colorTextDescription,
                  display: "flex",
                  alignItems: "center",
                  gap: 4,
                }}
              >
                <TeamOutlined style={{ fontSize: 11 }} />
                <span
                  style={{
                    overflow: "hidden",
                    textOverflow: "ellipsis",
                    whiteSpace: "nowrap",
                  }}
                >
                  {group.groupName}
                </span>
              </div>
              {group.rules.map((rule) => (
                <RuleRow
                  key={`${group.groupId}-${rule.name}`}
                  rule={rule}
                  token={token}
                  onClick={() => {
                    setExpanded(false);
                    onNavigateRule(rule.name, rule.group_id);
                  }}
                />
              ))}
            </div>
          ))}
          {mergedContent.trim() && (
            <div style={{ margin: "4px 12px 8px" }}>
              <div
                data-testid="rules-dynamic-island-merged-toggle"
                onClick={(e) => {
                  e.stopPropagation();
                  setShowMerged((v) => !v);
                }}
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  padding: "6px 4px",
                  fontSize: 11,
                  fontWeight: 600,
                  color: token.colorPrimary,
                  cursor: "pointer",
                  userSelect: "none",
                  borderTop: `1px solid ${token.colorBorderSecondary}`,
                }}
              >
                <CodeOutlined style={{ fontSize: 11 }} />
                {showMerged ? t("rules.island.hideMerged") : t("rules.island.showMerged")}
              </div>
              {showMerged && (
                <div
                  data-testid="rules-dynamic-island-merged-panel"
                  style={{
                    position: "relative",
                  }}
                >
                  <Tooltip title={mergedCopied ? t("common.copied") : t("rules.island.copyMerged")}>
                    <Button
                      aria-label={t("rules.island.copyMerged")}
                      data-testid="rules-dynamic-island-copy-merged"
                      type="text"
                      size="small"
                      icon={mergedCopied ? <CheckOutlined /> : <CopyOutlined />}
                      onClick={handleCopyMergedRules}
                      style={{
                        position: "absolute",
                        top: 6,
                        right: 6,
                        zIndex: 1,
                        color: mergedCopied ? token.colorSuccess : token.colorTextSecondary,
                        backgroundColor: token.colorBgContainer,
                        border: `1px solid ${token.colorBorderSecondary}`,
                      }}
                    />
                  </Tooltip>
                  <RuleEffectivenessCode
                    data-testid="rules-dynamic-island-merged-content"
                    content={mergedContent}
                    style={{
                      margin: 0,
                      padding: "8px 42px 8px 10px",
                      borderRadius: 8,
                      backgroundColor: token.colorFillQuaternary,
                      border: `1px solid ${token.colorBorderSecondary}`,
                      fontSize: 11,
                      lineHeight: 1.5,
                      fontFamily: "monospace",
                      color: token.colorText,
                      whiteSpace: "normal",
                      overflowX: "hidden",
                    }}
                  />
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function RuleRow({
  rule,
  token,
  onClick,
}: {
  rule: ActiveRuleItem;
  token: ReturnType<typeof theme.useToken>["token"];
  onClick: () => void;
}) {
  const { t } = useI18n();
  return (
    <div
      data-testid="rules-dynamic-island-rule-row"
      data-rule-name={rule.name}
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      style={{
        padding: "8px 16px",
        fontSize: 13,
        color: token.colorText,
        cursor: "pointer",
        display: "flex",
        alignItems: "center",
        gap: 8,
        transition: "background-color 0.15s",
      }}
      onMouseEnter={(e) => {
        (e.currentTarget as HTMLDivElement).style.backgroundColor =
          token.colorBgTextHover;
      }}
      onMouseLeave={(e) => {
        (e.currentTarget as HTMLDivElement).style.backgroundColor =
          "transparent";
      }}
    >
      <ThunderboltOutlined
        style={{ fontSize: 12, color: token.colorSuccess, flexShrink: 0 }}
      />
      <span
        style={{
          flex: 1,
          overflow: "hidden",
          textOverflow: "ellipsis",
          whiteSpace: "nowrap",
        }}
      >
        {rule.name}
      </span>
      <span
        style={{
          fontSize: 12,
          color: token.colorTextDescription,
          flexShrink: 0,
        }}
      >
        {t("rules.island.ruleCount", { count: rule.rule_count })}
      </span>
    </div>
  );
}
