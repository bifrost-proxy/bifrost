import type { ViewportState } from "../../components/Layout/viewportManager";

export interface IslandPosition {
  x: number;
  y: number;
}

export interface IslandBounds {
  left: number;
  right: number;
  top: number;
  bottom: number;
}

export interface IslandBoundsInput {
  viewport: Pick<
    ViewportState,
    "left" | "top" | "visibleWidth" | "visibleBottom" | "effectiveSafeArea"
  >;
  bottomBarHeight: number;
  topOffset: number;
  margin?: number;
}

export interface ResolveIslandGeometryInput {
  bounds: IslandBounds;
  triggerWidth: number;
  triggerHeight: number;
  position: IslandPosition | null;
  compact: boolean;
  avoidReplayBar: boolean;
  panelGap?: number;
  maxPanelHeight?: number;
}

export interface ResolvedIslandGeometry {
  x: number;
  y: number;
  openUp: boolean;
  panelTop: number;
  panelLeft: number;
  panelWidth: number;
  panelMaxHeight: number;
  availableSpaceAbove: number;
  availableSpaceBelow: number;
}

const DEFAULT_MARGIN = 6;
const DEFAULT_PANEL_GAP = 4;
const DEFAULT_MAX_PANEL_HEIGHT = 480;
const REPLAY_MODE_BAR_OFFSET = 48;

export function computeIslandBounds({
  viewport,
  bottomBarHeight,
  topOffset,
  margin = DEFAULT_MARGIN,
}: IslandBoundsInput): IslandBounds {
  const left = viewport.left + viewport.effectiveSafeArea.left + margin;
  const right = Math.max(
    left,
    viewport.left +
      viewport.visibleWidth -
      viewport.effectiveSafeArea.right -
      margin,
  );
  const top = viewport.top + viewport.effectiveSafeArea.top + topOffset;
  const bottomOcclusion =
    bottomBarHeight > 0 ? bottomBarHeight : viewport.effectiveSafeArea.bottom;
  const bottom = Math.max(top, viewport.visibleBottom - bottomOcclusion - margin);
  return { left, right, top, bottom };
}

export function clampIslandPosition(
  next: IslandPosition,
  bounds: IslandBounds,
  triggerWidth: number,
  triggerHeight: number,
): IslandPosition {
  const maxX = Math.max(bounds.left, bounds.right - triggerWidth);
  const maxY = Math.max(bounds.top, bounds.bottom - triggerHeight);
  return {
    x: Math.max(bounds.left, Math.min(next.x, maxX)),
    y: Math.max(bounds.top, Math.min(next.y, maxY)),
  };
}

export function resolveIslandGeometry({
  bounds,
  triggerWidth,
  triggerHeight,
  position,
  compact,
  avoidReplayBar,
  panelGap = DEFAULT_PANEL_GAP,
  maxPanelHeight = DEFAULT_MAX_PANEL_HEIGHT,
}: ResolveIslandGeometryInput): ResolvedIslandGeometry {
  const boundsWidth = Math.max(0, bounds.right - bounds.left);
  const defaultX = compact
    ? bounds.right - triggerWidth - (avoidReplayBar ? REPLAY_MODE_BAR_OFFSET : 0)
    : bounds.left + (boundsWidth - triggerWidth) / 2;
  const defaultY = bounds.top;

  const clamped = clampIslandPosition(
    position ?? { x: defaultX, y: defaultY },
    bounds,
    triggerWidth,
    triggerHeight,
  );

  const availableSpaceAbove = Math.max(0, clamped.y - panelGap - bounds.top);
  const availableSpaceBelow = Math.max(
    0,
    bounds.bottom - (clamped.y + triggerHeight + panelGap),
  );
  const openUp = availableSpaceAbove > availableSpaceBelow;
  const availableSpace = openUp ? availableSpaceAbove : availableSpaceBelow;
  const panelMaxHeight = Math.min(maxPanelHeight, availableSpace);

  const panelTop = openUp
    ? clamped.y - panelGap
    : clamped.y + triggerHeight + panelGap;

  const panelWidth = compact
    ? Math.min(500, Math.max(0, boundsWidth - 8))
    : Math.min(570, Math.max(0, boundsWidth - 8));
  const desiredPanelLeft = compact
    ? bounds.left + (boundsWidth - panelWidth) / 2
    : clamped.x + triggerWidth / 2 - panelWidth / 2;
  const maxPanelLeft = Math.max(bounds.left, bounds.right - panelWidth);
  const panelLeft = Math.max(
    bounds.left,
    Math.min(desiredPanelLeft, maxPanelLeft),
  );

  return {
    x: clamped.x,
    y: clamped.y,
    openUp,
    panelTop,
    panelLeft,
    panelWidth,
    panelMaxHeight,
    availableSpaceAbove,
    availableSpaceBelow,
  };
}
