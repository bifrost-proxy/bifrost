import { lazy, Suspense, useCallback, useEffect, useRef } from 'react';
import { parsePath, useSearchParams } from 'react-router-dom';
import { Segmented, Spin, theme } from 'antd';
import { FileTextOutlined, UsergroupAddOutlined } from '@ant-design/icons';
import SplitPane from '../../components/SplitPane';
import RuleList from './RuleList';
import RuleEditor from './RuleEditor';
import { useRulesStore } from '../../stores/useRulesStore';
import { useValuesStore } from '../../stores/useValuesStore';
import { useSyncStore } from '../../stores/useSyncStore';
import { notifyApiBusinessError } from '../../api/client';
import pushService from '../../services/pushService';
import { isDesktopShell, isMacDesktopShell } from '../../runtime';
import { useI18n } from '../../i18n';

const Groups = lazy(() => import('../Groups'));

const GROUP_PARAM = 'group';
const RULE_PARAM = 'rule';
const VIEW_PARAM = 'view';

function selectionKey(groupId: string | null, ruleName: string | null): string {
  return `${groupId ?? ''}\n${ruleName ?? ''}`;
}

function getUrlParams(): URLSearchParams {
  const search = isDesktopShell()
    ? parsePath(window.location.hash.slice(1)).search
    : window.location.search;
  return new URLSearchParams(search);
}

function syncGroupFromUrl() {
  const store = useRulesStore.getState();
  const params = getUrlParams();
  const groupParam = params.get(GROUP_PARAM);
  const initialGroupId = groupParam || null;
  if (initialGroupId !== store.activeGroupId) {
    useRulesStore.setState({
      activeGroupId: initialGroupId,
      isGroupMode: initialGroupId !== null,
      groupWritable: false,
      rules: [],
      selectedRuleName: null,
      currentRule: null,
      editingContent: {},
    });
  }
}

syncGroupFromUrl();

export default function Rules() {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const [searchParams, setSearchParams] = useSearchParams();
  const targetGroupParam = searchParams.get(GROUP_PARAM);
  const targetRuleParam = searchParams.get(RULE_PARAM);
  const viewParam = searchParams.get(VIEW_PARAM);
  const syncEnabled = useSyncStore((state) => state.syncStatus?.enabled ?? false);
  const showGroupsSwitcher = syncEnabled || viewParam === 'groups';
  const activeView: 'local' | 'groups' =
    showGroupsSwitcher && viewParam === 'groups' ? 'groups' : 'local';
  const error = useRulesStore((state) => state.error);
  const clearError = useRulesStore((state) => state.clearError);
  const rules = useRulesStore((state) => state.rules);
  const selectedRuleName = useRulesStore((state) => state.selectedRuleName);
  const selectRule = useRulesStore((state) => state.selectRule);
  const fetchRules = useRulesStore((state) => state.fetchRules);
  const setActiveGroupId = useRulesStore((state) => state.setActiveGroupId);
  const activeGroupId = useRulesStore((state) => state.activeGroupId);
  const loading = useRulesStore((state) => state.loading);
  const applyValuesSnapshot = useValuesStore((state) => state.applyValuesSnapshot);

  const initDoneRef = useRef(false);
  const hasLoadedOnceRef = useRef(false);
  const restoringRef = useRef(false);
  const handledUrlSelectionRef = useRef<string | null>(null);

  useEffect(() => {
    const storeHasState = rules.length > 0 && selectedRuleName !== null;

    if (storeHasState) {
      initDoneRef.current = true;
      hasLoadedOnceRef.current = true;
    }

    pushService.connect({ need_values: true });
    const unsubscribe = pushService.onValuesUpdate((data) => {
      applyValuesSnapshot(data.values);
    });

    return () => {
      unsubscribe();
      pushService.updateSubscription({ need_values: false });
      pushService.disconnectIfIdle();
    };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (loading) {
      hasLoadedOnceRef.current = true;
    }
  }, [loading]);

  useEffect(() => {
    if (initDoneRef.current) return;
    if (loading) return;
    if (!hasLoadedOnceRef.current) return;

    if (rules.length === 0) return;
    initDoneRef.current = true;
    restoringRef.current = true;
    handledUrlSelectionRef.current = selectionKey(targetGroupParam || null, targetRuleParam || null);

    const ruleParam = targetRuleParam;
    if (ruleParam) {
      const exists = rules.some((r) => r.name === ruleParam);
      if (exists) {
        selectRule(ruleParam);
        return;
      }
    }
    selectRule(rules[0].name);
  }, [rules, loading, targetRuleParam, selectRule]);

  useEffect(() => {
    if (!initDoneRef.current) return;

    const targetGroupId = targetGroupParam || null;
    const currentUrlSelection = selectionKey(targetGroupId, targetRuleParam || null);
    // Router location updates can still be pending in a React transition after
    // history has changed. A newer list selection must not restore that stale URL.
    const browserParams = getUrlParams();
    const browserUrlSelection = selectionKey(
      browserParams.get(GROUP_PARAM) || null,
      browserParams.get(RULE_PARAM) || null
    );
    if (currentUrlSelection !== browserUrlSelection) return;
    if (handledUrlSelectionRef.current === currentUrlSelection) return;
    handledUrlSelectionRef.current = currentUrlSelection;

    if (targetGroupId !== activeGroupId) {
      setActiveGroupId(targetGroupId);
      void fetchRules().then(() => {
        if (targetRuleParam) {
          void selectRule(targetRuleParam);
        }
      });
      return;
    }

    if (targetRuleParam && targetRuleParam !== selectedRuleName) {
      restoringRef.current = true;
      void selectRule(targetRuleParam);
    }
  }, [
    activeGroupId,
    fetchRules,
    selectRule,
    selectedRuleName,
    setActiveGroupId,
    targetGroupParam,
    targetRuleParam,
  ]);

  useEffect(() => {
    if (restoringRef.current) {
      restoringRef.current = false;
      return;
    }
    if (!initDoneRef.current) return;
    if (rules.length > 0 && !selectedRuleName) {
      selectRule(rules[0].name);
    }
  }, [rules, selectedRuleName, selectRule]);

  useEffect(() => {
    if (!initDoneRef.current) return;
    setSearchParams((prev) => {
      const next = new URLSearchParams(prev);
      if (activeGroupId) {
        next.set(GROUP_PARAM, activeGroupId);
      } else {
        next.delete(GROUP_PARAM);
      }
      if (selectedRuleName) {
        next.set(RULE_PARAM, selectedRuleName);
      } else {
        next.delete(RULE_PARAM);
      }
      handledUrlSelectionRef.current = selectionKey(activeGroupId, selectedRuleName);
      if (next.toString() === prev.toString()) return prev;
      return next;
    }, { replace: true });
  }, [activeGroupId, selectedRuleName, setSearchParams]);

  useEffect(() => {
    if (error) {
      notifyApiBusinessError(new Error(error), error);
      clearError();
    }
  }, [error, clearError]);

  const handleViewChange = useCallback(
    (nextView: 'local' | 'groups') => {
      setSearchParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          if (nextView === 'groups') {
            next.set(VIEW_PARAM, 'groups');
          } else {
            next.delete(VIEW_PARAM);
          }
          if (next.toString() === prev.toString()) return prev;
          return next;
        },
        { replace: true },
      );
    },
    [setSearchParams],
  );

  const containerStyle = {
    width: '100%',
    height: '100%',
    overflow: 'hidden',
    display: 'flex' as const,
    flexDirection: 'column' as const,
    backgroundColor: isMacDesktopShell() ? 'transparent' : token.colorBgContainer,
    position: 'relative' as const,
  };

  return (
    <div style={containerStyle} data-testid="rules-page">
      {showGroupsSwitcher && (
        <div
          data-testid="rules-view-switcher"
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            padding: '8px 16px',
            borderBottom: `1px solid ${token.colorBorderSecondary}`,
            backgroundColor: isMacDesktopShell() ? 'transparent' : token.colorBgContainer,
            flexShrink: 0,
          }}
        >
          <Segmented<'local' | 'groups'>
            size="small"
            value={activeView}
            onChange={handleViewChange}
            options={[
              {
                value: 'local',
                label: t('rules.view.local'),
                icon: <FileTextOutlined />,
              },
              {
                value: 'groups',
                label: t('rules.view.groups'),
                icon: <UsergroupAddOutlined />,
              },
            ]}
          />
        </div>
      )}
      <div style={{ flex: 1, minHeight: 0, overflow: 'hidden' }}>
        {activeView === 'groups' ? (
          <Suspense
            fallback={
              <Spin size="large" style={{ display: 'block', margin: '80px auto' }} />
            }
          >
            <Groups />
          </Suspense>
        ) : (
          <SplitPane
            selection={selectedRuleName}
            left={<RuleList />}
            right={<RuleEditor />}
            defaultLeftWidth="250px"
            minLeftWidth={200}
            minRightWidth={400}
          />
        )}
      </div>
    </div>
  );
}
