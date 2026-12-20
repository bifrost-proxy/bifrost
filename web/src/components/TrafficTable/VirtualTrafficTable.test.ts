import { act, createElement } from "react";
import { MemoryRouter } from "react-router-dom";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vitest";

import type { TrafficSummary } from "../../types";
import { defaultColumns } from "./trafficColumns";
import { useTrafficColumnStore } from "../../stores/useTrafficColumnStore";
import VirtualTrafficTable, {
  areTrafficRowPropsEqual,
  resolveRestoredScrollTop,
} from "./VirtualTrafficTable";

const createRecord = (
  overrides: Partial<TrafficSummary> = {},
): TrafficSummary => ({
  id: "REQ-1",
  sequence: 1,
  timestamp: 1710000000,
  method: "GET",
  url: "http://example.com/hello",
  status: 200,
  content_type: "application/json",
  request_size: 12,
  response_size: 34,
  duration_ms: 56,
  listener_port: 8801,
  host: "example.com",
  path: "/hello",
  protocol: "HTTP",
  client_ip: "127.0.0.1",
  has_rule_hit: false,
  matched_rule_count: 0,
  matched_protocols: [],
  start_time: "2026-05-07T00:00:00Z",
  ...overrides,
});

const createRowProps = (record: TrafficSummary) => ({
  record,
  columns: defaultColumns,
  liveNow: 1710000001,
  isSelected: false,
  isMultiSelected: false,
  isImported: false,
  translateY: 0,
  rowIndex: 0,
  borderColor: "#ddd",
  selectedBg: "#fff",
  multiSelectedBg: "#fff",
  importedBg: "#fff",
  breakpointBg: "#fffbe6",
  selectionAccent: "#1677ff",
  evenBg: "#fff",
  oddBg: "#fafafa",
  textSecondary: "#999",
  onRowClick: () => {},
  onRowDoubleClick: () => {},
  onRowContextMenu: () => {},
});

describe("areTrafficRowPropsEqual", () => {
  it("redraws a memoized row after changing the visible columns", () => {
    const prev = createRowProps(createRecord());
    expect(
      areTrafficRowPropsEqual(prev, {
        ...prev,
        columns: defaultColumns.slice(1),
      }),
    ).toBe(false);
  });

  it("returns false when listener_port changes", () => {
    const prev = createRowProps(createRecord({ listener_port: 8801 }));
    const next = createRowProps(createRecord({ listener_port: 8802 }));

    expect(areTrafficRowPropsEqual(prev, next)).toBe(false);
  });

  it("returns true when row props are unchanged", () => {
    const prev = createRowProps(createRecord());
    const next = createRowProps(createRecord());

    expect(areTrafficRowPropsEqual(prev, next)).toBe(true);
  });

  it("returns false when breakpoint phase or theme warning token changes", () => {
    const prev = {
      ...createRowProps(createRecord()),
      breakpointPhase: "request" as const,
    };
    const resumed = createRowProps(createRecord());
    const darkTheme = { ...prev, breakpointBg: "#2b2111" };

    expect(areTrafficRowPropsEqual(prev, resumed)).toBe(false);
    expect(areTrafficRowPropsEqual(prev, darkTheme)).toBe(false);
  });
});

describe("resolveRestoredScrollTop", () => {
  it("restores by business request id even after window items shift", () => {
    const data = Array.from({ length: 40 }, (_, index) => ({
      id: `REQ-${index + 20}`,
    }));
    const restored = resolveRestoredScrollTop({
      data,
      rowHeight: 36,
      headerHeight: 36,
      anchor: { id: "REQ-35", offset: 12, scrollTop: 180 },
      selectedId: "REQ-35",
      autoScroll: false,
      fallbackScrollTop: 180,
      maxScrollTop: 1200,
    });
    // REQ-35 is at index 15 -> 36 + 15 * 36 + 12 = 588 (not stale 180)
    expect(restored).toEqual({
      scrollTop: 588,
      anchor: { id: "REQ-35", offset: 12 },
    });
  });

  it("falls back to selectedId when anchor row was evicted and clamps to maxScrollTop", () => {
    const data = [{ id: "REQ-50" }, { id: "REQ-51" }, { id: "REQ-52" }];
    const restored = resolveRestoredScrollTop({
      data,
      rowHeight: 36,
      headerHeight: 36,
      anchor: { id: "REQ-1", offset: 4, scrollTop: 900 },
      selectedId: "REQ-52",
      autoScroll: true,
      fallbackScrollTop: 900,
      maxScrollTop: 80,
    });
    expect(restored).toEqual({
      scrollTop: 80,
      anchor: { id: "REQ-52", offset: 0 },
    });
  });
});

it("keeps embedded DevTools lists on defaults when Network has custom columns", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const { setColumns } = useTrafficColumnStore.getState();
  const container = document.createElement("div");
  const root = createRoot(container);
  try {
    setColumns(
      defaultColumns.map((c) => ({ ...c, visible: c.key === "path" })),
    );
    const renderHeader = async (configurable: boolean) => {
      await act(async () =>
        root.render(
          createElement(
            MemoryRouter,
            null,
            createElement(VirtualTrafficTable, {
              data: [],
              onOpenColumnSettings: configurable ? () => {} : undefined,
            }),
          ),
        ),
      );
      return container.querySelector('[data-testid="traffic-header"]')!;
    };
    const network = await renderHeader(true);
    expect(network.children).toHaveLength(1);
    expect(
      network.querySelector('[data-testid="traffic-resize-path"]'),
    ).not.toBeNull();
    const embedded = await renderHeader(false);
    expect(embedded.children).toHaveLength(16);
    expect(
      embedded.querySelector('[draggable="true"], [role="separator"]'),
    ).toBeNull();
  } finally {
    await act(async () => root.unmount());
    setColumns(defaultColumns);
    vi.unstubAllGlobals();
  }
});
