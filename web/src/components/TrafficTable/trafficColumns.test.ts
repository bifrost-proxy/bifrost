import { afterEach, describe, expect, it, vi } from "vitest";
import {
  TRAFFIC_COLUMNS_KEY,
  loadTrafficColumns,
  useTrafficColumnStore,
} from "../../stores/useTrafficColumnStore";
import {
  columnLayout,
  defaultColumns,
  moveColumn,
  normalizeColumns,
} from "./trafficColumns";

describe("Network column preferences", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    useTrafficColumnStore.getState().setColumns(defaultColumns);
  });

  it("preserves the original order, widths and flexible path", () => {
    expect(defaultColumns.map((c) => c.key)).toEqual([
      "sequence",
      "status_dot",
      "protocol",
      "method",
      "status",
      "client",
      "account_name",
      "device_name",
      "listener_port",
      "rules",
      "host",
      "upload_bytes",
      "download_bytes",
      "path",
      "content_type",
      "response_size",
      "duration_ms",
      "start_time",
      "end_time",
    ]);
    expect(defaultColumns.every((c) => c.visible)).toBe(true);
    expect(
      columnLayout(defaultColumns, { key: "client", width: 141 }).minWidth,
    ).toBe(1883);
    expect(columnLayout(defaultColumns)).toEqual({
      minWidth: 1882,
      gridTemplateColumns:
        "50px 24px 70px 70px 55px 140px 100px 112px 70px 60px 160px 80px 80px minmax(250px, 1fr) 80px 65px 55px 160px 160px",
    });
  });

  it("keeps one copy of known columns and appends newly introduced columns", () => {
    const result = normalizeColumns([
      null,
      0,
      { key: "old" },
      { key: "constructor" },
      { key: "path", visible: false, width: 123.9 },
      { key: "path", width: 300 },
      { key: "status", width: -1 },
      { key: "host", width: Number.POSITIVE_INFINITY },
      { key: "sequence", width: "96" },
    ]);
    expect(result).toHaveLength(defaultColumns.length);
    expect(result.slice(0, 5)).toEqual([
      { key: "path", visible: false, width: 124 },
      { key: "status", visible: true },
      { key: "host", visible: true },
      { key: "sequence", visible: true },
      { key: "status_dot", visible: true },
    ]);
    expect(result.at(-1)).toEqual(defaultColumns.at(-1));
  });

  it("recovers from malformed storage and a completely hidden layout", () => {
    localStorage.setItem(TRAFFIC_COLUMNS_KEY, "{");
    expect(loadTrafficColumns()).toEqual(defaultColumns);
    expect(normalizeColumns({})).toEqual(defaultColumns);
    expect(
      normalizeColumns(defaultColumns.map((c) => ({ ...c, visible: false }))),
    ).toEqual(defaultColumns);
  });

  it("clamps restored widths, including the narrower status indicator", () => {
    const result = normalizeColumns([
      { key: "host", width: 1 },
      { key: "status_dot", width: 1 },
      { key: "method", width: 1e7 },
    ]);
    expect(result.slice(0, 3).map((c) => c.width)).toEqual([48, 24, 4096]);
  });

  it("moves in both directions and retains hidden columns and manual widths", () => {
    const start = normalizeColumns([
      { key: "sequence" },
      { key: "client", visible: false },
      { key: "path", width: 300 },
    ]);
    const moved = moveColumn(start, "path", "sequence", false);
    expect(moved[0]).toEqual({ key: "path", width: 300, visible: true });
    expect(moved[2].visible).toBe(false);
    expect(moveColumn(moved, "path", "client", true)).toEqual(start);
    expect(moveColumn(start, "client", "client", true)).toBe(start);
  });

  it("sizes only the visible tracks and does not commit a width preview", () => {
    const visible = defaultColumns.filter(
      ({ key }) => key === "host" || key === "path",
    );
    expect(columnLayout(visible, { key: "path", width: 125 })).toEqual({
      minWidth: 285,
      gridTemplateColumns: "160px 125px",
    });
    expect(columnLayout(visible)).toEqual({
      minWidth: 410,
      gridTemplateColumns: "160px minmax(250px, 1fr)",
    });
    expect(columnLayout(visible.slice(0, 1)).minWidth).toBe(160);
  });

  it("persists only layout data, and removes it on reset", () => {
    const { setColumns } = useTrafficColumnStore.getState();
    const changed = normalizeColumns([
      { key: "host", width: 201 },
      { key: "client", visible: false },
    ]);
    setColumns(changed);
    expect(loadTrafficColumns()).toEqual(changed);
    setColumns(defaultColumns);
    expect(localStorage.getItem(TRAFFIC_COLUMNS_KEY)).toBeNull();
    expect(loadTrafficColumns()).toEqual(defaultColumns);
  });

  it("keeps changes in memory when storage is unavailable", () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("Quota exceeded");
    });
    const moved = moveColumn(defaultColumns, "method", "sequence", false);
    useTrafficColumnStore.getState().setColumns(moved);
    expect(useTrafficColumnStore.getState().columns).toEqual(moved);
  });
});
