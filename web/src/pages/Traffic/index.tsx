import {
  useEffect,
  useCallback,
  useRef,
  useMemo,
  useDeferredValue,
  useState,
  type CSSProperties,
} from "react";
import { useCompactWorkspace } from "../../components/Layout/mobileLayout";
import { getObservation } from "../../stores/observation";
import { useNavigate, useSearchParams } from "react-router-dom";
import { Button, message, Spin, theme } from "antd";
import { ThunderboltOutlined } from "@ant-design/icons";
import { useShallow } from "zustand/react/shallow";
import {
  useTrafficStore,
  applyTrafficRecordsMutationToFilteredRecords,
  hasAnyTrafficFilters,
  type PanelFilters,
} from "../../stores/useTrafficStore";
import {
  scanBoundedTrafficMatches,
  TRAFFIC_FILTER_INITIAL_MATCHES,
} from "../../stores/boundedTrafficFilter";
import { mergeBoundedTrafficWindow } from "../../stores/trafficWindow";
import { getTrafficPage } from "../../api/traffic";
import {
  isSystemProxyLiveEnabledByBifrost,
  useProxyStore,
} from "../../stores/useProxyStore";
import { useBreakpointStore } from "../../stores/useBreakpointStore";
import { useFilterPanelStore } from "../../stores/useFilterPanelStore";
import { useTrafficDetailWindowStore } from "../../stores/useTrafficDetailWindowStore";
import { useSearchStore } from "../../stores/useSearchStore";
import TrafficColumnSettings from "../../components/TrafficTable/TrafficColumnSettings";
import VirtualTrafficTable from "../../components/TrafficTable/VirtualTrafficTable";
import TrafficDetail from "../../components/TrafficDetail";
import Toolbar from "../../components/Toolbar";
import FilterBar from "../../components/FilterBar";
import ThreeSplitPane from "../../components/ThreeSplitPane";
import FilterPanel from "../../components/FilterPanel";
import SearchMode from "../../components/SearchMode";
import { buildSearchFilters } from "../../components/SearchMode/searchFilters";
import {
  decodeJsonFromQueryParam,
  encodeJsonForQueryParam,
} from "../../utils/urlState";
import {
  buildAppRouteUrl,
  isDesktopShell,
  isMacDesktopShell,
} from "../../runtime";
import {
  closeDesktopTrafficDetailWindow,
  DESKTOP_TRAFFIC_DETAIL_CLOSED_EVENT,
  openDesktopTrafficDetailWindow,
} from "../../desktop/tauri";
import { openTrafficDetailWindow } from "./detailWindow";
import { useI18n } from "../../i18n";
import pushService from "../../services/pushService";
import { usePerformanceModeStore } from "../../stores/usePerformanceModeStore";
import type {
  TrafficSummary,
  FilterCondition,
  ToolbarFilters,
  SearchScope,
} from "../../types";

const FILTER_PARAM = "filter";
const TOOLBAR_PARAM = "toolbar";
const PANEL_PARAM = "panel";
const SEARCH_PARAM = "search";

const serializeFilters = (filters: FilterCondition[]): string => {
  if (filters.length === 0) return "";
  return encodeJsonForQueryParam(filters);
};

const deserializeFilters = (str: string): FilterCondition[] => {
  if (!str) return [];
  const value = decodeJsonFromQueryParam<unknown>(str);
  if (!Array.isArray(value)) return [];
  return value
    .filter((v): v is Record<string, unknown> => !!v && typeof v === "object")
    .map((v) => ({
      id: typeof v.id === "string" ? v.id : "",
      field: typeof v.field === "string" ? v.field : "",
      operator: typeof v.operator === "string" ? v.operator : "",
      value: typeof v.value === "string" ? v.value : "",
      enabled: typeof v.enabled === "boolean" ? v.enabled : true,
    }))
    .filter((v) => v.id && v.field && v.operator);
};

const serializeToolbar = (toolbar: ToolbarFilters): string => {
  const hasFilters =
    toolbar.rule.length > 0 ||
    toolbar.protocol.length > 0 ||
    toolbar.type.length > 0 ||
    toolbar.status.length > 0 ||
    toolbar.imported.length > 0;
  if (!hasFilters) return "";
  return encodeJsonForQueryParam(toolbar);
};

const deserializeToolbar = (str: string): ToolbarFilters | null => {
  if (!str) return null;
  const value = decodeJsonFromQueryParam<unknown>(str);
  if (!value || typeof value !== "object") return null;
  const v = value as Record<string, unknown>;
  const toStringArray = (input: unknown): string[] =>
    Array.isArray(input)
      ? input.filter((x): x is string => typeof x === "string")
      : [];
  return {
    rule: toStringArray(v.rule),
    protocol: toStringArray(v.protocol),
    type: toStringArray(v.type),
    status: toStringArray(v.status),
    imported: toStringArray(v.imported),
  };
};

export default function Traffic() {
  const { t } = useI18n();
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const [searchParams, setSearchParams] = useSearchParams();
  const observationId = searchParams.get("observation");
  const observation = getObservation(observationId);
  const compact = useCompactWorkspace();
  const [pane, setPane] = useState<"rows" | "filters" | "detail">("rows");
  const prevObservationIdRef = useRef<string | null>(observationId);
  useEffect(() => {
    if (prevObservationIdRef.current !== observationId) {
      prevObservationIdRef.current = observationId;
      setPane("rows");
    }
  }, [observationId]);
  const [columnSettingsOpen, setColumnSettingsOpen] = useState(false);
  const openColumnSettings = useCallback(() => setColumnSettingsOpen(true), []);
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const superPerformanceMode = usePerformanceModeStore(
    (state) => state.superPerformanceMode,
  );
  const fetchPerformanceMode = usePerformanceModeStore(
    (state) => state.fetchPerformanceMode,
  );
  const setSuperPerformanceMode = usePerformanceModeStore(
    (state) => state.setSuperPerformanceMode,
  );
  const detachedPopupRef = useRef<Window | null>(null);
  const nativeDetachedWindowRef = useRef(false);

  const records = useTrafficStore((state) => state.records);
  const recordsMutation = useTrafficStore((state) => state.recordsMutation);
  const trafficEpochVersion = useTrafficStore((state) => state.trafficEpochVersion);
  const trafficDatabaseEpoch = useTrafficStore((state) => state.trafficDatabaseEpoch);
  const hasMore = useTrafficStore((state) => state.hasMore);
  const hasNewer = useTrafficStore((state) => state.hasNewer);
  const historyLoading = useTrafficStore((state) => state.historyLoading);
  const toolbarFilters = useTrafficStore((state) => state.toolbarFilters);
  const filterConditions = useTrafficStore((state) => state.filterConditions);
  const autoScroll = useTrafficStore((state) => state.autoScroll);
  const newRecordsCount = useTrafficStore((state) => state.newRecordsCount);
  const scrollTop = useTrafficStore((state) => state.scrollTop);
  const scrollAnchor = useTrafficStore((state) => state.scrollAnchor);
  const selectedId = useTrafficStore((state) => state.selectedId);
  const clientInfo = useTrafficStore(
    useShallow((state) => ({
      apps: state.availableClientApps,
      accounts: state.availableAccountNames,
      ips: state.availableClientIps,
      proxyPorts: state.availableProxyPorts,
      domains: state.availableDomains,
      appCounts: state.clientAppCounts,
      accountCounts: state.accountNameCounts,
      ipCounts: state.clientIpCounts,
      proxyPortCounts: state.proxyPortCounts,
      domainCounts: state.domainCounts,
    })),
  );
  const { currentRecord, requestBody, responseBody, requestRawBody, responseRawBody, detailLoading, detailError } =
    useTrafficStore(
      useShallow((state) => ({
        currentRecord: state.currentRecord,
        requestBody: state.requestBody,
        responseBody: state.responseBody,
        requestRawBody: state.requestRawBody,
        responseRawBody: state.responseRawBody,
        detailLoading: state.detailLoading,
        detailError: state.detailError,
      })),
    );

  const {
    fetchTrafficDetail,
    clearTraffic,
    clearing,
    backfillHistory,
    loadNewer,
    reloadRecords,
    setToolbarFilters,
    setFilterConditions,
    setAutoScroll,
    clearNewRecordsCount,
    initFromUrl,
    setScrollTop,
    setScrollAnchor,
    setSelectedId,
  } = useTrafficStore(
    useShallow((state) => ({
      fetchTrafficDetail: state.fetchTrafficDetail,
      clearTraffic: state.clearTraffic,
      clearing: state.clearing,
      backfillHistory: state.backfillHistory,
      loadNewer: state.loadNewer,
      reloadRecords: state.reloadRecords,
      setToolbarFilters: state.setToolbarFilters,
      setFilterConditions: state.setFilterConditions,
      setAutoScroll: state.setAutoScroll,
      clearNewRecordsCount: state.clearNewRecordsCount,
      initFromUrl: state.initFromUrl,
      setScrollTop: state.setScrollTop,
      setScrollAnchor: state.setScrollAnchor,
      setSelectedId: state.setSelectedId,
    })),
  );

  const showFilterBar = true;
  const systemProxy = useProxyStore((state) => state.systemProxy);
  const systemProxyLoading = useProxyStore((state) => state.loading);
  const toggleSystemProxy = useProxyStore((state) => state.toggleSystemProxy);

  const pendingOnly = useBreakpointStore((state) => state.pendingOnly);
  const setPendingOnly = useBreakpointStore((state) => state.setPendingOnly);
  const breakpointEnabled = useBreakpointStore((state) => state.enabled);
  const breakpointLoading = useBreakpointStore((state) => state.loading);
  const toggleBreakpoint = useBreakpointStore(
    (state) => state.toggleEnabled,
  );
  const pausedRequests = useBreakpointStore((state) => state.pausedRequests);
  const pausedResponses = useBreakpointStore((state) => state.pausedResponses);
  const breakpointPhases = useMemo(() => {
    const phases = new Map<string, "request" | "response">();
    for (const requestId of pausedRequests.keys()) phases.set(requestId, "request");
    for (const requestId of pausedResponses.keys()) phases.set(requestId, "response");
    return phases;
  }, [pausedRequests, pausedResponses]);

  const handleBreakpointToggle = useCallback(
    async (enabled: boolean) => {
      try {
        await toggleBreakpoint(enabled);

      } catch (error) {
        message.error(
          error instanceof Error ? error.message : t("traffic.page.breakpointUpdateFailed"),
        );
      }
    },
    [toggleBreakpoint, t],
  );

  useEffect(() => {
    useBreakpointStore.getState().connectPush();
  }, []);

  useEffect(() => {
    const refreshPerformanceMode = async () => {
      await fetchPerformanceMode(true);
    };

    void fetchPerformanceMode();
    pushService.connect({
      ...pushService.getSubscription(),
      settings_scopes: Array.from(
        new Set([
          ...(pushService.getSubscription().settings_scopes ?? []),
          "performance_config" as const,
        ]),
      ),
    });
    const unsubscribe = pushService.onSettingsUpdate((data) => {
      if (data.scope === "performance_config") {
        const maybeConfig = data.data as { traffic?: { super_performance_mode?: boolean } };
        if (typeof maybeConfig.traffic?.super_performance_mode === "boolean") {
          setSuperPerformanceMode(maybeConfig.traffic.super_performance_mode);
        } else {
          void refreshPerformanceMode();
        }
      }
    });

    return () => {
      unsubscribe();
    };
  }, [fetchPerformanceMode, setSuperPerformanceMode]);

  const filterPanelCollapsed = useFilterPanelStore(
    (state) => state.panelCollapsed,
  );
  const setFilterPanelCollapsed = useFilterPanelStore(
    (state) => state.setPanelCollapsed,
  );
  const filterPanelWidth = useFilterPanelStore((state) => state.panelWidth);
  const setFilterPanelWidth = useFilterPanelStore(
    (state) => state.setPanelWidth,
  );
  const detailPanelCollapsed = useFilterPanelStore(
    (state) => state.detailPanelCollapsed,
  );
  const setDetailPanelCollapsed = useFilterPanelStore(
    (state) => state.setDetailPanelCollapsed,
  );
  const selectedClientIps = useFilterPanelStore(
    (state) => state.selectedClientIps,
  );
  const selectedProxyPorts = useFilterPanelStore(
    (state) => state.selectedProxyPorts,
  );
  const selectedClientApps = useFilterPanelStore(
    (state) => state.selectedClientApps,
  );
  const selectedAccountNames = useFilterPanelStore(
    (state) => state.selectedAccountNames,
  );
  const selectedDomains = useFilterPanelStore((state) => state.selectedDomains);
  const setSelectedClientIps = useFilterPanelStore(
    (state) => state.setSelectedClientIps,
  );
  const setSelectedProxyPorts = useFilterPanelStore(
    (state) => state.setSelectedProxyPorts,
  );
  const setSelectedClientApps = useFilterPanelStore(
    (state) => state.setSelectedClientApps,
  );
  const setSelectedAccountNames = useFilterPanelStore(
    (state) => state.setSelectedAccountNames,
  );
  const setSelectedDomains = useFilterPanelStore(
    (state) => state.setSelectedDomains,
  );
  const filterPanelInitialized = useFilterPanelStore(
    (state) => state.initialized,
  );
  const detailDetached = useTrafficDetailWindowStore((state) => state.detached);
  const detachDetailWindow = useTrafficDetailWindowStore((state) => state.detach);
  const attachDetailWindow = useTrafficDetailWindowStore((state) => state.attach);

  const searchMode = useSearchStore((state) => state.mode);
  const setSearchMode = useSearchStore((state) => state.setMode);
  const searchKeyword = useSearchStore((state) => state.keyword);
  const setSearchKeyword = useSearchStore((state) => state.setKeyword);
  const searchScope = useSearchStore((state) => state.scope);
  const setSearchScope = useSearchStore((state) => state.setScope);

  const pendingUrlUpdateRef = useRef<Record<string, string>>({});
  const restoredSearchUrlRef = useRef<string | null>(null);

  const isDefaultSearchScope = useCallback((scope: SearchScope) => {
    return (
      scope.all === true &&
      scope.request_body === false &&
      scope.response_body === false &&
      scope.request_headers === false &&
      scope.response_headers === false &&
      scope.url === false &&
      scope.websocket_messages === false &&
      scope.sse_events === false
    );
  }, []);

  const serializePanel = useCallback(() => {
    const hasAny =
      selectedClientIps.length > 0 ||
      selectedProxyPorts.length > 0 ||
      selectedClientApps.length > 0 ||
      selectedAccountNames.length > 0 ||
      selectedDomains.length > 0;
    if (!hasAny) return "";
    return encodeJsonForQueryParam({
      clientIps: selectedClientIps,
      proxyPorts: selectedProxyPorts,
      clientApps: selectedClientApps,
      accountNames: selectedAccountNames,
      domains: selectedDomains,
    });
  }, [selectedAccountNames, selectedClientApps, selectedClientIps, selectedDomains, selectedProxyPorts]);

  const deserializePanel = useCallback((str: string) => {
    const toStringArray = (input: unknown): string[] =>
      Array.isArray(input)
        ? input.filter(
            (x): x is string => typeof x === "string" && x.length > 0,
          )
        : [];
    const value = decodeJsonFromQueryParam<unknown>(str || "");
    if (!value || typeof value !== "object") {
      return { clientIps: [], proxyPorts: [], clientApps: [], accountNames: [], domains: [] };
    }
    const v = value as Record<string, unknown>;
    return {
      clientIps: toStringArray(v.clientIps),
      proxyPorts: toStringArray(v.proxyPorts),
      clientApps: toStringArray(v.clientApps),
      accountNames: toStringArray(v.accountNames),
      domains: toStringArray(v.domains),
    };
  }, []);

  const serializeSearch = useCallback(() => {
    const shouldPersist =
      searchMode === "search" ||
      searchKeyword.trim().length > 0 ||
      !isDefaultSearchScope(searchScope);
    if (!shouldPersist) return "";
    return encodeJsonForQueryParam({
      mode: searchMode,
      keyword: searchKeyword,
      scope: searchScope,
    });
  }, [isDefaultSearchScope, searchKeyword, searchMode, searchScope]);

  const deserializeSearch = useCallback((str: string) => {
    const value = decodeJsonFromQueryParam<unknown>(str || "");
    if (!value || typeof value !== "object") return null;
    const v = value as Record<string, unknown>;
    const mode: "normal" | "search" = v.mode === "search" ? "search" : "normal";
    const keyword = typeof v.keyword === "string" ? v.keyword : "";
    const scopeValue = v.scope;
    if (!scopeValue || typeof scopeValue !== "object") {
      return { mode, keyword, scope: null as SearchScope | null };
    }
    const s = scopeValue as Record<string, unknown>;
    const scope: SearchScope = {
      request_body: s.request_body === true,
      response_body: s.response_body === true,
      request_headers: s.request_headers === true,
      response_headers: s.response_headers === true,
      url: s.url === true,
      websocket_messages: s.websocket_messages === true,
      sse_events: s.sse_events === true,
      all: s.all !== false,
    };
    return { mode, keyword, scope };
  }, []);

  const handleSystemProxyToggle = useCallback(
    async (enabled: boolean) => {
      const success = await toggleSystemProxy(enabled);
      if (success) {
        message.success(
          enabled
            ? t("traffic.page.systemProxyEnabled")
            : t("traffic.page.systemProxyDisabled"),
        );
      } else {
        const proxyError = useProxyStore.getState().error;
        message.error(proxyError || t("traffic.page.systemProxyToggleFailed"));
      }
    },
    [toggleSystemProxy, t],
  );

  useEffect(() => {
    const pending = pendingUrlUpdateRef.current;
    const pendingKeys = Object.keys(pending);
    if (
      pendingKeys.length > 0 &&
      pendingKeys.every((k) => (searchParams.get(k) || "") === pending[k])
    ) {
      pendingUrlUpdateRef.current = {};
      restoredSearchUrlRef.current = searchParams.toString();
      return;
    }

    const hasAnyStateParam = [
      FILTER_PARAM,
      TOOLBAR_PARAM,
      PANEL_PARAM,
      SEARCH_PARAM,
    ].some((k) => searchParams.has(k));
    if (!hasAnyStateParam) {
      restoredSearchUrlRef.current = null;
      return;
    }

    const filterParam = searchParams.get(FILTER_PARAM) || "";
    const toolbarParam = searchParams.get(TOOLBAR_PARAM) || "";
    const panelParam = searchParams.get(PANEL_PARAM) || "";
    const searchParam = searchParams.get(SEARCH_PARAM) || "";
    const restoredSearchUrl = searchParams.toString();
    if (restoredSearchUrlRef.current === restoredSearchUrl) return;
    restoredSearchUrlRef.current = restoredSearchUrl;

    const filtersFromUrl = deserializeFilters(filterParam);
    const toolbarFromUrl = deserializeToolbar(toolbarParam);
    initFromUrl(filtersFromUrl, toolbarFromUrl);

    const panelFromUrl = deserializePanel(panelParam);
    setSelectedClientIps(panelFromUrl.clientIps);
    setSelectedProxyPorts(panelFromUrl.proxyPorts);
    setSelectedClientApps(panelFromUrl.clientApps);
    setSelectedAccountNames(panelFromUrl.accountNames);
    setSelectedDomains(panelFromUrl.domains);

    const searchFromUrl = deserializeSearch(searchParam);
    if (!searchFromUrl) {
      setSearchMode("normal");
      setSearchKeyword("");
      setSearchScope({ all: true });
      return;
    }

    setSearchMode(searchFromUrl.mode);
    setSearchKeyword(searchFromUrl.keyword);
    setSearchScope(
      !searchFromUrl.scope || searchFromUrl.scope.all === true
        ? { all: true }
        : searchFromUrl.scope,
    );
    if (searchFromUrl.mode === "search") {
      void useSearchStore.getState().search(buildSearchFilters());
    }
  }, [
    deserializePanel,
    deserializeSearch,
    initFromUrl,
    searchParams,
    setSearchKeyword,
    setSearchMode,
    setSearchScope,
    setSelectedClientApps,
    setSelectedAccountNames,
    setSelectedClientIps,
    setSelectedProxyPorts,
    setSelectedDomains,
  ]);

  useEffect(() => {
    const filterStr = serializeFilters(filterConditions);
    const toolbarStr = serializeToolbar(toolbarFilters);
    const panelStr = serializePanel();
    const searchStr = serializeSearch();
    const currentFilterStr = searchParams.get(FILTER_PARAM) || "";
    const currentToolbarStr = searchParams.get(TOOLBAR_PARAM) || "";
    const currentPanelStr = searchParams.get(PANEL_PARAM) || "";
    const currentSearchStr = searchParams.get(SEARCH_PARAM) || "";

    if (
      filterStr === currentFilterStr &&
      toolbarStr === currentToolbarStr &&
      panelStr === currentPanelStr &&
      searchStr === currentSearchStr
    ) {
      return;
    }

    pendingUrlUpdateRef.current = {
      [FILTER_PARAM]: filterStr,
      [TOOLBAR_PARAM]: toolbarStr,
      [PANEL_PARAM]: panelStr,
      [SEARCH_PARAM]: searchStr,
    };
    setSearchParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (filterStr) {
          next.set(FILTER_PARAM, filterStr);
        } else {
          next.delete(FILTER_PARAM);
        }

        if (toolbarStr) {
          next.set(TOOLBAR_PARAM, toolbarStr);
        } else {
          next.delete(TOOLBAR_PARAM);
        }

        if (panelStr) {
          next.set(PANEL_PARAM, panelStr);
        } else {
          next.delete(PANEL_PARAM);
        }

        if (searchStr) {
          next.set(SEARCH_PARAM, searchStr);
        } else {
          next.delete(SEARCH_PARAM);
        }

        return next;
      },
      { replace: true },
    );
  }, [
    filterConditions,
    searchKeyword,
    searchMode,
    searchScope,
    selectedClientApps,
    selectedAccountNames,
    selectedClientIps,
    selectedProxyPorts,
    selectedDomains,
    serializePanel,
    serializeSearch,
    setSearchParams,
    searchParams,
    toolbarFilters,
  ]);

  const lastAutoFetchSelectedIdRef = useRef<string | null>(null);
  const previousDetachedRef = useRef(detailDetached);

  useEffect(() => {
    if (!selectedId) {
      lastAutoFetchSelectedIdRef.current = null;
      return;
    }
    if (lastAutoFetchSelectedIdRef.current === selectedId) {
      return;
    }
    if (currentRecord?.id === selectedId) {
      lastAutoFetchSelectedIdRef.current = selectedId;
      return;
    }
    lastAutoFetchSelectedIdRef.current = selectedId;
    fetchTrafficDetail(selectedId);
  }, [currentRecord?.id, fetchTrafficDetail, selectedId]);

  useEffect(() => {
    if (detailDetached) {
      if (!detailPanelCollapsed) {
        setDetailPanelCollapsed(true);
      }
    } else if (previousDetachedRef.current) {
      setDetailPanelCollapsed(false);
    }

    previousDetachedRef.current = detailDetached;
  }, [detailDetached, detailPanelCollapsed, setDetailPanelCollapsed]);

  useEffect(() => {
    if (!detailDetached) {
      return;
    }

    const timer = window.setInterval(() => {
      if (nativeDetachedWindowRef.current) {
        return;
      }
      const popup = detachedPopupRef.current;
      if (!popup || popup.closed) {
        detachedPopupRef.current = null;
        attachDetailWindow();
      }
    }, 400);

    return () => {
      window.clearInterval(timer);
    };
  }, [attachDetailWindow, detailDetached]);

  useEffect(() => {
    if (!isDesktopShell()) {
      return;
    }

    const handleNativeDetailWindowClosed = () => {
      nativeDetachedWindowRef.current = false;
      attachDetailWindow();
    };
    window.addEventListener(
      DESKTOP_TRAFFIC_DETAIL_CLOSED_EVENT,
      handleNativeDetailWindowClosed,
    );
    return () => {
      window.removeEventListener(
        DESKTOP_TRAFFIC_DETAIL_CLOSED_EVENT,
        handleNativeDetailWindowClosed,
      );
    };
  }, [attachDetailWindow]);

  const handleSelect = useCallback(
    (record: TrafficSummary) => {
      setSelectedId(record.id);
      if (!scrollAnchor) {
        setScrollAnchor({ id: record.id, offset: 0, scrollTop });
      }
      if (compact && !detailDetached) setPane("detail");
    },
    [compact, detailDetached, scrollAnchor, scrollTop, setScrollAnchor, setSelectedId],
  );

  const handleClearAll = useCallback(async () => {
    const success = await clearTraffic();
    if (success) {
      message.success(t("traffic.page.trafficCleared"));
      // The store clears selection within the DELETE's database generation.
      // A newer selection must survive this page callback's delayed response.
    } else if (useTrafficStore.getState().error) {
      message.error(useTrafficStore.getState().error);
    }
  }, [clearTraffic, t]);

  const handleFilterConditionsChange = useCallback(
    (conditions: FilterCondition[]) => {
      setFilterConditions(conditions);
    },
    [setFilterConditions],
  );

  const handleDetailPanelToggle = useCallback(() => {
    if (compact) setPane((p) => p === "detail" ? "rows" : "detail");
    else setDetailPanelCollapsed(!detailPanelCollapsed);
  }, [compact, detailPanelCollapsed, setDetailPanelCollapsed]);

  const handleFilterPanelToggle = useCallback(() => {
    if (compact) setPane((p) => p === "filters" ? "rows" : "filters");
    else setFilterPanelCollapsed(!filterPanelCollapsed);
  }, [compact, filterPanelCollapsed, setFilterPanelCollapsed]);

  const handleDoubleClick = useCallback(
    (record: TrafficSummary) => {
      setSelectedId(record.id);
      if (compact) setPane("detail");
      else if (detailPanelCollapsed) {
        setDetailPanelCollapsed(false);
      }
    },
    [compact, detailPanelCollapsed, setDetailPanelCollapsed, setSelectedId],
  );

  const handleOpenDetailInNewWindow = useCallback(
    async (record: TrafficSummary) => {
      setSelectedId(record.id);

      const popupId =
        typeof crypto !== "undefined" && "randomUUID" in crypto
          ? crypto.randomUUID()
          : `traffic-detail-${Date.now()}-${Math.random().toString(16).slice(2, 8)}`;
      const url = buildAppRouteUrl(
        `/traffic/detail?detached=1&popupId=${encodeURIComponent(popupId)}&id=${encodeURIComponent(record.id)}`,
      );
      const desktop = isDesktopShell();
      const existingPopup = detachedPopupRef.current;
      const reusingBrowserPopup =
        !desktop && !!existingPopup && !existingPopup.closed;

      if (desktop) {
        nativeDetachedWindowRef.current = true;
        detachDetailWindow(popupId);
      } else if (reusingBrowserPopup) {
        detachDetailWindow(popupId);
      }

      try {
        const result = await openTrafficDetailWindow({
          desktop,
          recordId: record.id,
          popupId,
          url,
          existingPopup,
          openDesktop: openDesktopTrafficDetailWindow,
          openBrowser: (popupUrl) =>
            window.open(
              popupUrl,
              "_blank",
              "popup=yes,width=1440,height=900",
            ),
        });

        if (result.kind === "browser") {
          if (!result.popup) {
            message.error(t("traffic.page.openDetailWindowFailed"));
            return;
          }
          detachedPopupRef.current = result.popup;
          if (!reusingBrowserPopup) {
            detachDetailWindow(popupId);
          }
        }
      } catch (error) {
        nativeDetachedWindowRef.current = false;
        attachDetailWindow();
        console.error("Failed to open native traffic detail window", error);
        message.error(t("traffic.page.openDetailWindowFailed"));
      }
    },
    [attachDetailWindow, detachDetailWindow, setSelectedId, t],
  );

  const handleAttachDetailWindow = useCallback(() => {
    const nativeWindow = nativeDetachedWindowRef.current;
    attachDetailWindow();
    nativeDetachedWindowRef.current = false;
    if (nativeWindow) {
      void closeDesktopTrafficDetailWindow().catch((error) => {
        console.error("Failed to close native traffic detail window", error);
      });
    }
    detachedPopupRef.current?.close();
    detachedPopupRef.current = null;
  }, [attachDetailWindow]);

  const handleScrollPositionChange = useCallback(
    (isAtBottom: boolean) => {
      setAutoScroll(isAtBottom);
    },
    [setAutoScroll],
  );

  const handleScrollToBottom = useCallback(() => {
    clearNewRecordsCount();
    if (hasNewer) {
      void reloadRecords();
    }
  }, [clearNewRecordsCount, hasNewer, reloadRecords]);

  const handleScrollTopChange = useCallback(
    (newScrollTop: number) => {
      setScrollTop(newScrollTop);
    },
    [setScrollTop],
  );

  const handleSearchModeToggle = useCallback(() => {
    setSearchMode(searchMode === "search" ? "normal" : "search");
  }, [searchMode, setSearchMode]);

  const handleOpenPerformanceSettings = useCallback(() => {
    navigate("/settings?tab=performance&highlight=super-performance-mode");
  }, [navigate]);

  const panelFilters = useMemo<PanelFilters>(
    () => ({
      clientIps: selectedClientIps,
      proxyPorts: selectedProxyPorts,
      clientApps: selectedClientApps,
      accountNames: selectedAccountNames,
      domains: selectedDomains,
    }),
    [selectedClientIps, selectedProxyPorts, selectedClientApps, selectedAccountNames, selectedDomains],
  );

  const deferredToolbarFilters = useDeferredValue(toolbarFilters);
  const scopedConditions = useMemo(
    () =>
      observation
        ? [...observation.conditions, ...filterConditions]
        : filterConditions,
    [observation, filterConditions],
  );
  const deferredFilterConditions = useDeferredValue(scopedConditions);
  const deferredPanelFilters = useDeferredValue(panelFilters);
  const filtersActive = useMemo(
    () => hasAnyTrafficFilters(
      deferredToolbarFilters,
      deferredFilterConditions,
      deferredPanelFilters,
    ),
    [deferredFilterConditions, deferredPanelFilters, deferredToolbarFilters],
  );
  const [filteredRecords, setFilteredRecords] = useState<TrafficSummary[]>([]);
  const [filteredCursor, setFilteredCursor] = useState<number | null>(null);
  const [filteredHasMore, setFilteredHasMore] = useState(false);
  const [filterLoading, setFilterLoading] = useState(false);
  const [filterLoadingMore, setFilterLoadingMore] = useState(false);
  const filterGenerationRef = useRef(0);
  const appliedMutationVersionRef = useRef(recordsMutation.version);

  const [filterResetVersion, setFilterResetVersion] = useState(
    recordsMutation.version,
  );
  useEffect(
    () =>
      useTrafficStore.subscribe((state, previous) => {
        // React may coalesce a reset and the following incremental batch. Keep
        // the reset signal before a later mutation replaces the store's journal.
        if (
          state.recordsMutation.reset &&
          state.records.length > 0 &&
          state.recordsMutation.version !== previous.recordsMutation.version
        )
          setFilterResetVersion(state.recordsMutation.version);
      }),
    [],
  );

  useEffect(() => {
    const generation = ++filterGenerationRef.current;
    // This scan owns the current reset, including a confirmed database epoch
    // change and the first authoritative identity. An initial scan may have
    // read a different database before the store's first HTTP/Push response.
    // The later mutation effect must not cancel this new generation.
    appliedMutationVersionRef.current =
      useTrafficStore.getState().recordsMutation.version;
    if (!filtersActive) {
      setFilteredRecords([]);
      setFilteredCursor(null);
      setFilteredHasMore(false);
      setFilterLoading(false);
      setFilterLoadingMore(false);
      return;
    }

    setFilteredRecords([]);
    setFilteredCursor(null);
    setFilteredHasMore(false);
    setFilterLoading(true);
    setFilterLoadingMore(false);

    void scanBoundedTrafficMatches({
      fetchPage: getTrafficPage,
      toolbar: deferredToolbarFilters,
      conditions: deferredFilterConditions,
      panel: deferredPanelFilters,
      isCurrent: () => generation === filterGenerationRef.current,
    }).then((result) => {
      if (result.cancelled || generation !== filterGenerationRef.current) {
        return;
      }
      const latestTrafficState = useTrafficStore.getState();
      const serverOldestSequence = latestTrafficState.serverOldestSequence;
      appliedMutationVersionRef.current = latestTrafficState.recordsMutation.version;
      setFilteredRecords(
        serverOldestSequence === null
          ? result.records
          : result.records.filter(
            (record) => record.sequence >= serverOldestSequence,
          ),
      );
      setFilteredCursor(result.cursor);
      setFilteredHasMore(result.hasMore);
      setFilterLoading(false);
    }).catch((error) => {
      if (generation === filterGenerationRef.current) {
        console.error("Failed to scan filtered traffic", error);
        setFilterLoading(false);
      }
    });

    return () => {
      if (generation === filterGenerationRef.current) {
        filterGenerationRef.current += 1;
      }
    };
  }, [
    deferredFilterConditions,
    deferredPanelFilters,
    deferredToolbarFilters,
    filtersActive,
    trafficEpochVersion,
    trafficDatabaseEpoch,
    filterResetVersion,
  ]);

  useEffect(() => {
    if (
      filtersActive &&
      recordsMutation.reset &&
      records.length === 0 &&
      recordsMutation.version !== appliedMutationVersionRef.current
    ) {
      filterGenerationRef.current += 1;
      appliedMutationVersionRef.current = recordsMutation.version;
      setFilteredRecords([]);
      setFilteredCursor(null);
      setFilteredHasMore(false);
      setFilterLoading(false);
      setFilterLoadingMore(false);
      return;
    }

    if (
      !filtersActive ||
      filterLoading ||
      recordsMutation.reset ||
      recordsMutation.version === appliedMutationVersionRef.current
    ) {
      return;
    }

    appliedMutationVersionRef.current = recordsMutation.version;
    setFilteredRecords((current) => {
      const updated = applyTrafficRecordsMutationToFilteredRecords(
        current,
        recordsMutation,
        deferredToolbarFilters,
        deferredFilterConditions,
        deferredPanelFilters,
      );
      return mergeBoundedTrafficWindow([], updated, "newer").records;
    });
  }, [
    deferredFilterConditions,
    deferredPanelFilters,
    deferredToolbarFilters,
    filterLoading,
    filtersActive,
    records.length,
    recordsMutation,
  ]);

  const handleLoadOlderFiltered = useCallback(async () => {
    if (
      !filtersActive ||
      filterLoading ||
      filterLoadingMore ||
      !filteredHasMore ||
      filteredCursor === null
    ) {
      return;
    }

    const generation = filterGenerationRef.current;
    setFilterLoadingMore(true);
    try {
      const result = await scanBoundedTrafficMatches({
        fetchPage: getTrafficPage,
        toolbar: deferredToolbarFilters,
        conditions: deferredFilterConditions,
        panel: deferredPanelFilters,
        initialRecords: filteredRecords,
        cursor: filteredCursor,
        targetMatches: TRAFFIC_FILTER_INITIAL_MATCHES,
        isCurrent: () => generation === filterGenerationRef.current,
      });
      if (!result.cancelled && generation === filterGenerationRef.current) {
        const serverOldestSequence = useTrafficStore.getState().serverOldestSequence;
        setFilteredRecords(
          serverOldestSequence === null
            ? result.records
            : result.records.filter(
              (record) => record.sequence >= serverOldestSequence,
            ),
        );
        setFilteredCursor(result.cursor);
        setFilteredHasMore(result.hasMore);
      }
    } catch (error) {
      if (generation === filterGenerationRef.current) {
        console.error("Failed to load older filtered traffic", error);
      }
    } finally {
      if (generation === filterGenerationRef.current) {
        setFilterLoadingMore(false);
      }
    }
  }, [
    deferredFilterConditions,
    deferredPanelFilters,
    deferredToolbarFilters,
    filterLoading,
    filterLoadingMore,
    filteredCursor,
    filteredHasMore,
    filteredRecords,
    filtersActive,
  ]);

  const displayedRecords = useMemo(() => {
    const candidates = filtersActive ? filteredRecords : records;
    return pendingOnly
      ? candidates.filter((record) => breakpointPhases.has(record.id))
      : candidates;
  }, [filtersActive, filteredRecords, records, pendingOnly, breakpointPhases]);

  const styles = useMemo<Record<string, CSSProperties>>(
    () => {
      const macDesktopShell = isMacDesktopShell();
      return {
        container: {
          display: "flex",
          flexDirection: "column",
          height: "100%",
          overflow: "hidden",
          position: "relative",
          backgroundColor: macDesktopShell ? "transparent" : token.colorBgContainer,
        },
        filterBarWrapper: {
          padding: "8px 16px",
          backgroundColor: token.colorBgContainer,
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
        },
        mainContent: {
          flex: 1,
          overflow: "hidden",
          backgroundColor: macDesktopShell ? "transparent" : token.colorBgContainer,
        },
        centerWrapper: {
          display: "flex",
          flexDirection: "column",
          height: "100%",
          overflow: "hidden",
        },
        tableWrapper: {
          flex: 1,
          minHeight: 0,
          position: "relative",
          backgroundColor: token.colorBgContainer,
        },
        performanceModeLoading: {
          position: "absolute",
          inset: 0,
          zIndex: 100,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          backgroundColor: token.colorBgContainer,
        },
        detailWrapper: {
          height: "100%",
          backgroundColor: token.colorBgContainer,
          overflow: "hidden",
        },
        detailContent: {
          height: "100%",
          padding: 4,
          overflow: "auto",
        },
      };
    },
    [token],
  );

  const renderCenter = () => (
    <div style={styles.centerWrapper}>
      {showFilterBar && (
        <div style={styles.filterBarWrapper}>
          <FilterBar
            filters={filterConditions}
            onFiltersChange={handleFilterConditionsChange}
            availableClientApps={clientInfo.apps}
            availableClientIps={clientInfo.ips}
            onSearchModeToggle={observation ? undefined : handleSearchModeToggle}
            isSearchMode={!observation && searchMode === "search"}
          />
        </div>
      )}
      <div style={styles.tableWrapper}>
        {!observation && searchMode === "search" ? (
          <SearchMode
            onSelect={handleSelect}
            onDoubleClick={handleDoubleClick}
            selectedId={selectedId}
            breakpointPhases={breakpointPhases}
            pendingOnly={pendingOnly}
          />
        ) : (
          <VirtualTrafficTable
            onOpenColumnSettings={openColumnSettings}
            data={displayedRecords}
            breakpointPhases={breakpointPhases}
            onSelect={handleSelect}
            onDoubleClick={handleDoubleClick}
            selectedId={selectedId}
            selectedIds={selectedIds}
            onSelectedIdsChange={setSelectedIds}
            onLoadOlder={filtersActive ? handleLoadOlderFiltered : backfillHistory}
            hasOlder={filtersActive ? filteredHasMore : hasMore}
            onLoadNewer={filtersActive ? undefined : loadNewer}
            hasNewer={filtersActive ? false : hasNewer}
            loadingMore={filtersActive ? filterLoadingMore : historyLoading}
            autoScroll={autoScroll}
            onScrollPositionChange={handleScrollPositionChange}
            newRecordsCount={newRecordsCount}
            onScrollToBottom={handleScrollToBottom}
            initialScrollTop={scrollTop}
            onScrollTopChange={handleScrollTopChange}
            initialScrollAnchor={scrollAnchor}
            onScrollAnchorChange={setScrollAnchor}
          />
        )}
        {(observation || searchMode === "normal") && filterLoading && (
          <div
            data-testid="traffic-filter-loading"
            style={{
              position: "absolute",
              inset: 0,
              display: "flex",
              alignItems: "center",
              justifyContent: "center",
              pointerEvents: "none",
              background: token.colorBgContainer,
            }}
          >
            <Spin size="small" tip={t("traffic.page.filteringHistory")} />
          </div>
        )}
      </div>
    </div>
  );

  const renderDetail = () => (
    <div style={styles.detailWrapper} data-testid="traffic-detail-pane">
      <div style={styles.detailContent}>
        <TrafficDetail
          record={currentRecord}
          requestBody={requestBody}
          responseBody={responseBody}
          requestRawBody={requestRawBody}
          responseRawBody={responseRawBody}
          loading={detailLoading}
          error={detailError}
          onOpenInNewWindow={handleOpenDetailInNewWindow}
          onSelectById={setSelectedId}
        />
      </div>
    </div>
  );

  const renderFilterPanel = () => (
    <FilterPanel
      availableClientIps={clientInfo.ips}
      availableProxyPorts={clientInfo.proxyPorts}
      availableClientApps={clientInfo.apps}
      availableAccountNames={clientInfo.accounts}
      availableDomains={clientInfo.domains}
      clientIpCounts={clientInfo.ipCounts}
      proxyPortCounts={clientInfo.proxyPortCounts}
      clientAppCounts={clientInfo.appCounts}
      accountNameCounts={clientInfo.accountCounts}
      domainCounts={clientInfo.domainCounts}
    />
  );

  if (observationId && !observation) {
    return (
      <div style={{ padding: 16 }}>
        {t("settings.observe.expired")}
        <Button type="link" onClick={() => navigate("/settings?tab=metrics")}>
          {t("settings.observe.back")}
        </Button>
      </div>
    );
  }

  const groupLabels = {
    client_ips: t("settings.usage.ips"),
    devices: t("settings.usage.devices"),
    accounts: t("settings.usage.accounts"),
    hosts: t("settings.usage.hosts"),
  };
  return (
    <div
      style={styles.container}
      data-testid="traffic-page"
    >
      {observation && (
        <div
          data-testid="observation-scope"
          style={{
            display: "flex",
            gap: 12,
            alignItems: "center",
            padding: "4px 12px",
            flexWrap: "wrap",
            background: token.colorFillQuaternary,
          }}
        >
          <Button
            type="link"
            size="small"
            onClick={() => navigate(observation.returnUrl, { replace: true })}
          >
            ← {t("settings.observe.back")}
          </Button>
          <strong style={{ overflowWrap: "anywhere" }}>
            {groupLabels[observation.focus.group]}
            {" = "}
            {observation.focus.name ?? t("settings.usage.unbound")}
          </strong>
          {compact && pane !== "rows" ? (
            <Button size="small" onClick={() => setPane("rows")}>
              {t("settings.observe.rows")}
            </Button>
          ) : (
            <span style={{ color: token.colorTextSecondary, fontSize: 12 }}>
              {t("settings.observe.scope")}
            </span>
          )}
          <Button
            size="small"
            type="link"
            onClick={() =>
              setSearchParams(
                (prev) => {
                  const next = new URLSearchParams(prev);
                  next.delete("observation");
                  return next;
                },
                { replace: true },
              )
            }
          >
            {t("settings.observe.remove")}
          </Button>
        </div>
      )}
      {compact && !observation && pane !== "rows" && (
        <Button type="link" onClick={() => setPane("rows")}>
          ← {t("settings.observe.rows")}
        </Button>
      )}
      <Toolbar
        columnSettings={
          searchMode === "normal" && (
            <TrafficColumnSettings
              open={columnSettingsOpen}
              onOpenChange={setColumnSettingsOpen}
            />
          )
        }
        filters={toolbarFilters}
        onClearAll={handleClearAll}
        clearing={clearing}
        onFilterChange={setToolbarFilters}
        systemProxyEnabled={
          systemProxy ? isSystemProxyLiveEnabledByBifrost(systemProxy) : false
        }
        systemProxySupported={systemProxy?.supported}
        systemProxyLoading={systemProxyLoading}
        onSystemProxyToggle={handleSystemProxyToggle}
        filterPanelCollapsed={compact ? pane !== "filters" : filterPanelCollapsed}
        onFilterPanelToggle={handleFilterPanelToggle}
        detailPanelCollapsed={compact ? pane !== "detail" : detailPanelCollapsed}
        onDetailPanelToggle={handleDetailPanelToggle}
        detailDetached={detailDetached}
        onAttachDetailWindow={handleAttachDetailWindow}
        pendingOnly={pendingOnly}
        onPendingOnlyChange={setPendingOnly}
        breakpointEnabled={breakpointEnabled}
        breakpointLoading={breakpointLoading}
        onBreakpointToggle={handleBreakpointToggle}
      />

      {superPerformanceMode && (
        <div
          data-testid="traffic-super-performance-banner"
          style={{
            display: "flex",
            alignItems: "center",
            gap: 8,
            padding: "3px 12px",
            background: token.colorInfoBg,
            color: token.colorTextSecondary,
            fontSize: 12,
          }}
        >
          <ThunderboltOutlined />
          <span>{t("traffic.page.superPerformanceDescription")}</span>
          <Button
            size="small"
            type="link"
            onClick={handleOpenPerformanceSettings}
            data-testid="traffic-super-performance-disable-button"
          >
            {t("traffic.page.openPerformanceSettings")}
          </Button>
        </div>
      )}
      <div style={styles.mainContent}>
        {!filterPanelInitialized ? (
          <div style={{ flex: 1 }} />
        ) : compact ? (
          pane === "filters" ? renderFilterPanel() : pane === "detail" ? renderDetail() : renderCenter()
        ) : (
          <ThreeSplitPane
            left={renderFilterPanel()}
            center={renderCenter()}
            right={renderDetail()}
            leftWidth={filterPanelWidth}
            minLeftWidth={180}
            maxLeftWidth={350}
            minCenterWidth={400}
            minRightWidth={350}
            leftCollapsed={filterPanelCollapsed}
            rightCollapsed={detailPanelCollapsed}
            onLeftWidthChange={setFilterPanelWidth}
            keepRightMountedWhenCollapsed
          />
        )}
      </div>
      {superPerformanceMode === null && (
        <div
          data-testid="traffic-performance-loading"
          style={styles.performanceModeLoading}
        >
          <Spin size="large" tip={t("traffic.page.loadingNetwork")} />
        </div>
      )}
    </div>
  );
}
