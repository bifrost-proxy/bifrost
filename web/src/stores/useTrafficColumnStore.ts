import { create } from "zustand";
import {
  defaultColumns,
  normalizeColumns,
  type TrafficColumn,
} from "../components/TrafficTable/trafficColumns";

export const TRAFFIC_COLUMNS_KEY = "bifrost-traffic-columns-v1";

export function loadTrafficColumns() {
  try {
    const raw = localStorage.getItem(TRAFFIC_COLUMNS_KEY);
    return raw ? normalizeColumns(JSON.parse(raw)) : defaultColumns;
  } catch {
    return defaultColumns;
  }
}

interface TrafficColumnStore {
  columns: TrafficColumn[];
  setColumns: (columns: TrafficColumn[]) => void;
}

export const useTrafficColumnStore = create<TrafficColumnStore>((set) => ({
  columns: loadTrafficColumns(),
  setColumns: (columns) => {
    const next =
      columns === defaultColumns ? defaultColumns : normalizeColumns(columns);
    set({ columns: next });
    try {
      if (next === defaultColumns) localStorage.removeItem(TRAFFIC_COLUMNS_KEY);
      else localStorage.setItem(TRAFFIC_COLUMNS_KEY, JSON.stringify(next));
    } catch {
      // Private browsing or a full quota must not block editing this session.
    }
  },
}));
