import { useCallback, useEffect, useMemo, useState, type CSSProperties } from "react";
import {
  Alert,
  Badge,
  Button,
  Card,
  Checkbox,
  Descriptions,
  Drawer,
  Empty,
  Form,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Timeline,
  Tooltip,
  Typography,
  message,
  theme,
} from "antd";
import ManagerSecurity from "./ManagerSecurity";
import ManagerList from "./ManagerList";
import styles from "./Manager.module.css";
import {
  BranchesOutlined,
  CloudServerOutlined,
  DeleteOutlined,
  DesktopOutlined,
  EyeOutlined,
  FolderOpenOutlined,
  InboxOutlined,
  LinkOutlined,
  PlayCircleOutlined,
  RedoOutlined,
  ReloadOutlined,
  SendOutlined,
  StopOutlined,
} from "@ant-design/icons";
import * as imGatewayApi from "../../../../api/imGateway";
import type {
  ExternalCliGatewayConfig,
  ImProviderAgentMode,
  LocalCliSessionEntry,
  ManagedDeviceInfo,
  ManagerTask,
  ManagerTaskEvent,
  ManagerTaskStatus,
  ManagerWorkspaceInfo,
} from "../../../../api/imGateway";
import { normalizeApiErrorMessage } from "../../../../api/client";
import { useI18n } from "../../../../i18n";
import ManagerSchedulesSection from "./ManagerSchedulesSection";

const { Text, Title } = Typography;

function statusColor(status: ManagerTaskStatus): string {
  switch (status) {
    case "running":
      return "processing";
    case "queued":
      return "cyan";
    case "needs_input":
      return "warning";
    case "completed":
      return "success";
    case "failed":
      return "error";
    case "stopped":
      return "default";
    case "archived":
      return "default";
  }
}

function isActiveStatus(status: ManagerTaskStatus): boolean {
  return status === "queued" || status === "running" || status === "needs_input";
}

export default function AgentManagerPanel() {
  const { token } = theme.useToken();
  const { t } = useI18n();

  const [workspaces, setWorkspaces] = useState<ManagerWorkspaceInfo[]>([]);
  const [tasks, setTasks] = useState<ManagerTask[]>([]);
  const [devices, setDevices] = useState<ManagedDeviceInfo[]>([]);
  const [externalCliConfig, setExternalCliConfig] =
    useState<ExternalCliGatewayConfig | null>(null);
  const [loading, setLoading] = useState(false);

  const [providerFilter, setProviderFilter] = useState<string | undefined>(undefined);
  const [statusFilter, setStatusFilter] = useState<string | undefined>(undefined);
  const [includeArchived, setIncludeArchived] = useState(false);
  const [switchingModeId, setSwitchingModeId] = useState<string | null>(null);

  const [selectedTask, setSelectedTask] = useState<ManagerTask | null>(null);
  const [selectedEvents, setSelectedEvents] = useState<ManagerTaskEvent[]>([]);
  const [queuedFollowUps, setQueuedFollowUps] = useState<string[]>([]);
  const [drawerLoading, setDrawerLoading] = useState(false);
  const [followUpText, setFollowUpText] = useState("");
  const [followUpMode, setFollowUpMode] =
    useState<imGatewayApi.WorkerSendMode>("steer");
  const [sendingFollowUp, setSendingFollowUp] = useState(false);

  const [spawnModalOpen, setSpawnModalOpen] = useState(false);
  const [spawning, setSpawning] = useState(false);
  const [spawnForm] = Form.useForm();

  const [adoptModalOpen, setAdoptModalOpen] = useState(false);
  const [localSessions, setLocalSessions] = useState<LocalCliSessionEntry[]>([]);
  const [localSessionsLoading, setLocalSessionsLoading] = useState(false);
  const [adoptingId, setAdoptingId] = useState<string | null>(null);

  const runnerIds = useMemo(
    () => imGatewayApi.selectableRunnerIds(externalCliConfig),
    [externalCliConfig],
  );

  const loadAll = useCallback(
    async (silent = false) => {
      if (!silent) setLoading(true);
      try {
        const [wsList, taskList, deviceList, cliCfg] = await Promise.all([
          imGatewayApi.listManagerWorkspaces(),
          imGatewayApi.listManagerTasks({
            providerId: providerFilter,
            status: statusFilter,
            includeArchived,
            limit: 100,
          }),
          imGatewayApi.listManagerDevices(),
          imGatewayApi.getExternalCliConfig().catch(() => null),
        ]);
        setWorkspaces(wsList);
        setTasks(taskList);
        setDevices(deviceList);
        if (cliCfg) setExternalCliConfig(cliCfg);
      } catch (err) {
        if (!silent) {
          message.error(normalizeApiErrorMessage(err, "Failed to load Agent Manager state"));
        }
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [includeArchived, providerFilter, statusFilter],
  );

  useEffect(() => {
    void loadAll();
    const timer = window.setInterval(() => void loadAll(true), 5000);
    return () => window.clearInterval(timer);
  }, [loadAll]);

  const openTaskDrawer = useCallback(async (task: ManagerTask) => {
    setSelectedTask(task);
    setDrawerLoading(true);
    try {
      const detail = await imGatewayApi.getManagerTask(task.taskId);
      setSelectedTask(detail.task);
      setSelectedEvents(detail.events || []);
      setQueuedFollowUps(detail.queuedFollowUps || []);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to load worker details"));
    } finally {
      setDrawerLoading(false);
    }
  }, []);

  const handleToggleProviderMode = async (
    workspace: ManagerWorkspaceInfo,
    nextMode: ImProviderAgentMode,
  ) => {
    setSwitchingModeId(workspace.providerId);
    try {
      await imGatewayApi.updateProvider(workspace.providerId, {
        agent_config: { mode: nextMode },
      });
      message.success(
        t("imGateway.mode.switched", {
          mode:
            nextMode === "manager"
              ? t("imGateway.mode.manager")
              : t("imGateway.mode.direct"),
        }),
      );
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, t("imGateway.mode.switchFailed")));
    } finally {
      setSwitchingModeId(null);
    }
  };

  const openSpawnModal = (defaultProviderId?: string) => {
    const providerId =
      defaultProviderId ||
      providerFilter ||
      workspaces[0]?.providerId ||
      undefined;
    const ws = workspaces.find((item) => item.providerId === providerId);
    spawnForm.resetFields();
    spawnForm.setFieldsValue({
      providerId,
      runnerId: externalCliConfig?.defaultRunnerId || runnerIds[0],
      workDir: ws?.defaultTargetWorkDir || "",
      worktree: false,
      device: "local",
      showProgressCard: ws?.showWorkerProgressCard ?? true,
    });
    setSpawnModalOpen(true);
  };

  const handleSpawnSubmit = async () => {
    try {
      const values = await spawnForm.validateFields();
      setSpawning(true);
      await imGatewayApi.spawnManagerTask({
        prompt: values.prompt,
        name: values.name?.trim() || undefined,
        providerId: values.providerId || undefined,
        runnerId: values.runnerId || undefined,
        model: values.model?.trim() || undefined,
        reasoningEffort: values.reasoningEffort?.trim() || undefined,
        workDir: values.workDir?.trim() || undefined,
        worktree: Boolean(values.worktree),
        branch: values.branch?.trim() || undefined,
        device:
          values.device && values.device !== "local" ? values.device : undefined,
        silent: values.showProgressCard === false,
      });
      message.success("Worker spawned");
      setSpawnModalOpen(false);
      await loadAll(true);
    } catch (err) {
      if (err && typeof err === "object" && "errorFields" in err) return;
      message.error(normalizeApiErrorMessage(err, "Failed to spawn worker"));
    } finally {
      setSpawning(false);
    }
  };

  const handleStopTask = async (taskId: string) => {
    try {
      await imGatewayApi.stopManagerTask(taskId);
      message.success("Worker stopped");
      await loadAll(true);
      if (selectedTask?.taskId === taskId) {
        const detail = await imGatewayApi.getManagerTask(taskId);
        setSelectedTask(detail.task);
        setSelectedEvents(detail.events || []);
      }
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to stop worker"));
    }
  };

  const handleRetryTask = async (taskId: string) => {
    try {
      await imGatewayApi.retryManagerTask(taskId);
      message.success("Worker restarted");
      await loadAll(true);
      if (selectedTask?.taskId === taskId) {
        const detail = await imGatewayApi.getManagerTask(taskId);
        setSelectedTask(detail.task);
        setSelectedEvents(detail.events || []);
        setQueuedFollowUps(detail.queuedFollowUps || []);
      }
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to retry worker"));
    }
  };

  const handleArchiveTask = async (taskId: string, cleanupWorktree: boolean) => {
    try {
      await imGatewayApi.archiveManagerTask(taskId, cleanupWorktree);
      message.success(cleanupWorktree ? "Archived & cleaned worktree" : "Archived");
      if (selectedTask?.taskId === taskId) {
        setSelectedTask(null);
      }
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to archive worker"));
    }
  };

  const handleArchiveFinished = async () => {
    try {
      const res = await imGatewayApi.archiveFinishedManagerTasks({
        providerId: providerFilter,
        cleanupWorktree: false,
      });
      message.success(`Archived ${res.archivedCount} finished worker(s)`);
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to archive finished workers"));
    }
  };

  const handleDeleteTask = async (task: ManagerTask) => {
    try {
      await imGatewayApi.deleteManagerTask(task.taskId, {
        force: isActiveStatus(task.status),
        cleanupWorktree: Boolean(task.worktreePath),
      });
      message.success("Worker deleted");
      if (selectedTask?.taskId === task.taskId) {
        setSelectedTask(null);
      }
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to delete worker"));
    }
  };

  const handleSendFollowUp = async () => {
    if (!selectedTask || !followUpText.trim()) return;
    setSendingFollowUp(true);
    try {
      const res = await imGatewayApi.sendManagerTaskMessage(
        selectedTask.taskId,
        followUpText.trim(),
        { mode: followUpMode },
      );
      setFollowUpText("");
      message.success(
        res.delivery === "queued"
          ? `Queued (#${res.queuePosition ?? 1})`
          : res.delivery === "guided"
            ? "Steered running worker"
            : "Sent to worker",
      );
      const detail = await imGatewayApi.getManagerTask(selectedTask.taskId);
      setSelectedTask(detail.task);
      setSelectedEvents(detail.events || []);
      setQueuedFollowUps(detail.queuedFollowUps || []);
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to send message to worker"));
    } finally {
      setSendingFollowUp(false);
    }
  };

  const handleAnswerDecision = async (taskId: string, optionIndex: number) => {
    try {
      await imGatewayApi.answerManagerTask(taskId, { optionIndex });
      message.success("Decision forwarded to worker");
      const detail = await imGatewayApi.getManagerTask(taskId);
      setSelectedTask(detail.task);
      setSelectedEvents(detail.events || []);
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to answer decision"));
    }
  };

  const openAdoptModal = async () => {
    setAdoptModalOpen(true);
    setLocalSessionsLoading(true);
    try {
      const result = await imGatewayApi.listManagerLocalSessions(undefined, 30);
      setLocalSessions(result.sessions || []);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to discover local CLI sessions"));
    } finally {
      setLocalSessionsLoading(false);
    }
  };

  const handleAdoptSession = async (session: LocalCliSessionEntry) => {
    setAdoptingId(session.id);
    try {
      await imGatewayApi.adoptManagerLocalSession({
        externalSessionId: session.id,
        adapter: session.adapter,
        name: session.title,
        providerId: providerFilter || workspaces[0]?.providerId,
      });
      message.success(`Adopted ${session.adapter} session`);
      setAdoptModalOpen(false);
      await loadAll(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to adopt local session"));
    } finally {
      setAdoptingId(null);
    }
  };

  const statuses: ManagerTaskStatus[] = [
    "running",
    "queued",
    "needs_input",
    "completed",
    "failed",
    "stopped",
    "archived",
  ];
  const statusLabel = (status: ManagerTaskStatus) =>
    t(`imGateway.manager.status.${status}`);
  const remoteDevices = devices.filter((d) => !d.isLocal);

  return (
    <div
      data-testid="agent-manager-panel"
      className={styles.manager}
      style={
        {
          "--manager-fill": token.colorFillQuaternary,
          "--manager-line": token.colorBorderSecondary,
          "--manager-text": token.colorText,
          "--manager-secondary": token.colorTextSecondary,
        } as CSSProperties
      }
    >
      <Card size="small" className={styles.section}>
        <div className={styles.toolbar}>
          <Title level={5}>
            <FolderOpenOutlined /> {t("imGateway.manager.workspacesTitle")}
          </Title>
          <div className={styles.actions}>
            <ManagerSecurity workspaces={workspaces} preferred={providerFilter} />
            <Button
              size="small"
              icon={<LinkOutlined />}
              onClick={() => void openAdoptModal()}
              data-testid="manager-adopt-session-btn"
            >
              {t("imGateway.manager.adoptSession")}
            </Button>
            <Button
              size="small"
              type="primary"
              icon={<PlayCircleOutlined />}
              onClick={() => openSpawnModal()}
              data-testid="manager-spawn-worker-btn"
            >
              {t("imGateway.manager.spawnWorker")}
            </Button>
            <Tooltip title={t("imGateway.manager.refresh")}>
              <Button
                size="small"
                aria-label={t("imGateway.manager.refresh")}
                icon={<ReloadOutlined />}
                loading={loading}
                onClick={() => void loadAll()}
              />
            </Tooltip>
          </div>
        </div>
        {workspaces.length === 0 ? (
          <Empty
            image={Empty.PRESENTED_IMAGE_SIMPLE}
            description={t("imGateway.manager.workspacesEmpty")}
          />
        ) : (
          <div className={styles.workspaces}>
            {workspaces.map((ws) => (
              <div
                key={ws.providerId}
                className={styles.workspace}
                data-testid={`manager-workspace-card-${ws.providerId}`}
              >
                <div className={styles.heading}>
                  <strong
                    className={styles.clip}
                    title={ws.displayName || ws.providerId}
                  >
                    {ws.displayName || ws.providerId}
                  </strong>
                  <Tooltip title={t("imGateway.mode.hint")}>
                    <Switch
                      size="small"
                      aria-label={ws.providerId}
                      checked={ws.mode === "manager"}
                      loading={switchingModeId === ws.providerId}
                      checkedChildren="Manager"
                      unCheckedChildren="Direct"
                      data-testid={`manager-workspace-mode-switch-${ws.providerId}`}
                      onChange={(checked) =>
                        void handleToggleProviderMode(
                          ws,
                          checked ? "manager" : "direct",
                        )
                      }
                    />
                  </Tooltip>
                </div>
                <div className={styles.metadata}>
                  {ws.displayName && ws.displayName !== ws.providerId && (
                    <span className={styles.clip} title={ws.providerId}>
                      {ws.providerId}
                    </span>
                  )}
                  <span>
                    {t("imGateway.manager.activeCount", {
                      count: ws.activeTaskCount,
                      max: ws.maxConcurrency,
                    })}
                  </span>
                  <span>
                    {t("imGateway.manager.totalCount", {
                      count: ws.totalTaskCount,
                    })}
                  </span>
                  {ws.showWorkerProgressCard && (
                    <span>{t("imGateway.manager.progressCardBadge")}</span>
                  )}
                </div>
                <code className={styles.path} title={ws.workspacePath}>
                  <bdi>{ws.workspacePath}</bdi>
                </code>
              </div>
            ))}
          </div>
        )}
        {devices.length > 0 && (
          <div className={styles.devices}>
            <Text type="secondary">{t("imGateway.manager.devicesTitle")}</Text>
            {devices.map((device) => (
              <span
                key={device.id}
                className={styles.device}
                data-testid={`manager-device-tag-${device.id}`}
              >
                {device.isLocal ? <DesktopOutlined /> : <CloudServerOutlined />}
                <span className={styles.clip} title={device.deviceName}>
                  {device.deviceName}
                </span>
                <Text type="secondary">
                  {device.platform} ·{" "}
                  {device.isLocal
                    ? t("imGateway.manager.localDevice")
                    : device.expired
                      ? t("imGateway.manager.expired")
                      : t("imGateway.manager.paired")}
                </Text>
              </span>
            ))}
          </div>
        )}
      </Card>
      <Card size="small" className={styles.section}>
        <div className={styles.toolbar}>
          <div className={styles.heading}>
            <Title level={5}>{t("imGateway.manager.workersTitle")}</Title>
            <Badge
              count={tasks.filter((item) => isActiveStatus(item.status)).length}
              showZero
              color={token.colorPrimary}
            />
          </div>
          <div className={styles.filters}>
            <Select
              allowClear
              size="small"
              aria-label={t("imGateway.manager.colProvider")}
              placeholder={t("imGateway.manager.allProviders")}
              value={providerFilter}
              onChange={setProviderFilter}
              options={workspaces.map((ws) => ({
                label:
                  ws.displayName && ws.displayName !== ws.providerId
                    ? `${ws.displayName} (${ws.providerId})`
                    : ws.providerId,
                value: ws.providerId,
              }))}
            />
            <Select
              allowClear
              size="small"
              aria-label={t("imGateway.manager.colStatus")}
              placeholder={t("imGateway.manager.allStatuses")}
              value={statusFilter}
              onChange={setStatusFilter}
              options={statuses.map((st) => ({
                label: statusLabel(st),
                value: st,
              }))}
            />
            <Checkbox
              checked={includeArchived}
              onChange={(e) => setIncludeArchived(e.target.checked)}
            >
              {t("imGateway.manager.includeArchived")}
            </Checkbox>
            <Button
              size="small"
              icon={<InboxOutlined />}
              onClick={() => void handleArchiveFinished()}
              data-testid="manager-archive-finished-btn"
            >
              {t("imGateway.manager.archiveFinished")}
            </Button>
          </div>
        </div>
        <ManagerList
          testId="manager-workers-table"
          items={tasks}
          loading={loading}
          pageSize={15}
          rowKey={(task) => task.taskId}
          key={JSON.stringify([providerFilter, statusFilter, includeArchived])}
          empty={t("imGateway.manager.noWorkers")}
          render={(task) => (
            <>
              <div className={styles.content}>
                <div className={styles.heading}>
                  <Tag color={statusColor(task.status)}>
                    {statusLabel(task.status)}
                  </Tag>
                  <strong className={styles.clip} title={task.name}>
                    {task.name || task.taskId}
                  </strong>
                </div>
                {task.lastEventSummary && (
                  <div className={styles.summary} title={task.lastEventSummary}>
                    {task.lastEventSummary}
                  </div>
                )}
                <div className={styles.metadata}>
                  <code className={styles.clip} title={task.taskId}>
                    {task.taskId}
                  </code>
                  <span className={styles.clip} title={task.providerId}>
                    {task.providerId}
                  </span>
                  <span className={styles.clip} title={task.runnerId}>
                    {task.runnerId}
                  </span>
                  {task.role === "adopted" && (
                    <span>{t("imGateway.manager.adopted")}</span>
                  )}
                  {task.progressCardMessageId && (
                    <span>{t("imGateway.manager.progressCardBadge")}</span>
                  )}
                </div>
              </div>
              <div className={styles.context}>
                <div className={styles.iconLine}>
                  <FolderOpenOutlined />
                  <span title={task.workDir} className={styles.path}>
                    <bdi>{task.workDir}</bdi>
                  </span>
                </div>
                {task.worktreeBranch && (
                  <div className={styles.iconLine}>
                    <BranchesOutlined />
                    <span className={styles.clip} title={task.worktreeBranch}>
                      {task.worktreeBranch}
                    </span>
                  </div>
                )}
                {task.deviceName && (
                  <div className={styles.iconLine}>
                    <CloudServerOutlined />
                    <span className={styles.clip} title={task.deviceName}>
                      {task.deviceName}
                    </span>
                  </div>
                )}
              </div>
              <div className={styles.actions}>
                <Button
                  size="small"
                  icon={<EyeOutlined />}
                  onClick={() => void openTaskDrawer(task)}
                  data-testid={`manager-task-inspect-${task.taskId}`}
                >
                  {t("imGateway.manager.actionLogs")}
                </Button>
                {isActiveStatus(task.status) ? (
                  <Button
                    size="small"
                    danger
                    icon={<StopOutlined />}
                    onClick={() => void handleStopTask(task.taskId)}
                    data-testid={`manager-task-stop-${task.taskId}`}
                  >
                    {t("imGateway.manager.actionStop")}
                  </Button>
                ) : task.status !== "archived" ? (
                  task.worktreePath ? (
                    <Popconfirm
                      title={t("imGateway.manager.actionArchiveCleanup")}
                      onConfirm={() =>
                        void handleArchiveTask(task.taskId, true)
                      }
                    >
                      <Button
                        size="small"
                        icon={<InboxOutlined />}
                        data-testid={`manager-task-archive-${task.taskId}`}
                      >
                        {t("imGateway.manager.actionArchive")}
                      </Button>
                    </Popconfirm>
                  ) : (
                    <Button
                      size="small"
                      icon={<InboxOutlined />}
                      onClick={() => void handleArchiveTask(task.taskId, false)}
                      data-testid={`manager-task-archive-${task.taskId}`}
                    >
                      {t("imGateway.manager.actionArchive")}
                    </Button>
                  )
                ) : null}
                {!isActiveStatus(task.status) && task.status !== "archived" && (
                  <Tooltip title={t("imGateway.manager.retry")}>
                    <Button
                      size="small"
                      aria-label={t("imGateway.manager.retry")}
                      icon={<RedoOutlined />}
                      onClick={() => void handleRetryTask(task.taskId)}
                      data-testid={`manager-task-retry-${task.taskId}`}
                    />
                  </Tooltip>
                )}
                <Popconfirm
                  title={t("imGateway.manager.deleteConfirm")}
                  onConfirm={() => void handleDeleteTask(task)}
                >
                  <Button
                    size="small"
                    danger
                    type="text"
                    aria-label={t("common.delete")}
                    icon={<DeleteOutlined />}
                    data-testid={`manager-task-delete-${task.taskId}`}
                  />
                </Popconfirm>
              </div>
            </>
          )}
        />
      </Card>

      <ManagerSchedulesSection
        workspaces={workspaces}
        providerFilter={providerFilter}
        runnerIds={runnerIds}
        defaultRunnerId={externalCliConfig?.defaultRunnerId}
      />

      {/* Spawn Worker Modal */}
      <Modal
        title={t("imGateway.manager.spawnModalTitle")}
        open={spawnModalOpen}
        onCancel={() => setSpawnModalOpen(false)}
        onOk={() => void handleSpawnSubmit()}
        confirmLoading={spawning}
        width={620}
      >
        <Form form={spawnForm} layout="vertical">
          <Form.Item name="providerId" label={t("imGateway.manager.colProvider")}>
            <Select
              allowClear
              options={workspaces.map((ws) => ({
                label: `${ws.displayName || ws.providerId} (${ws.providerId})`,
                value: ws.providerId,
              }))}
            />
          </Form.Item>
          <Form.Item name="name" label={t("imGateway.manager.nameLabel")}>
            <Input placeholder="e.g. Fix QUIC timeout test" />
          </Form.Item>
          <Form.Item
            name="prompt"
            label={t("imGateway.manager.promptLabel")}
            rules={[{ required: true }]}
          >
            <Input.TextArea rows={4} placeholder="Describe the task for the worker..." />
          </Form.Item>
          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="runnerId"
              label={t("imGateway.manager.colRunner")}
              style={{ flex: 1 }}
            >
              <Select
                allowClear
                options={runnerIds.map((id) => ({ label: id, value: id }))}
              />
            </Form.Item>
            <Form.Item
              name="device"
              label={t("imGateway.manager.deviceLabel")}
              style={{ flex: 1 }}
            >
              <Select
                options={[
                  { label: t("imGateway.manager.localDevice"), value: "local" },
                  ...remoteDevices.map((d) => ({
                    label: `${d.deviceName} (${d.platform})${d.expired ? " [expired]" : ""}`,
                    value: d.id,
                    disabled: d.expired,
                  })),
                ]}
              />
            </Form.Item>
          </Space>
          <Space size={12} style={{ display: "flex" }}>
            <Form.Item name="model" label="Model" style={{ flex: 1 }}>
              <Input placeholder="gpt-5.4 / claude-sonnet-4-6" />
            </Form.Item>
            <Form.Item
              name="reasoningEffort"
              label="Effort"
              style={{ flex: 1 }}
            >
              <Select
                allowClear
                placeholder="low / medium / high / xhigh"
                options={[
                  { label: "low", value: "low" },
                  { label: "medium", value: "medium" },
                  { label: "high", value: "high" },
                  { label: "xhigh", value: "xhigh" },
                ]}
              />
            </Form.Item>
          </Space>
          <Form.Item name="workDir" label={t("imGateway.field.workDir")}>
            <Input placeholder="/abs/path/to/repo" />
          </Form.Item>
          <Space size={24} wrap>
            <Form.Item
              name="worktree"
              label={t("imGateway.manager.worktreeLabel")}
              valuePropName="checked"
            >
              <Switch />
            </Form.Item>
            <Form.Item
              name="showProgressCard"
              label={t("imGateway.manager.showWorkerProgressCard")}
              valuePropName="checked"
            >
              <Switch />
            </Form.Item>
          </Space>
          <Form.Item name="branch" label={t("imGateway.manager.branchLabel")}>
            <Input placeholder="feat/worker-branch" />
          </Form.Item>
        </Form>
      </Modal>

      {/* Adopt Local CLI Session Modal */}
      <Modal
        title={t("imGateway.manager.adoptModalTitle")}
        open={adoptModalOpen}
        onCancel={() => setAdoptModalOpen(false)}
        footer={null}
        width={720}
      >
        <Table
          rowKey={(row) => `${row.adapter}:${row.id}`}
          size="small"
          loading={localSessionsLoading}
          dataSource={localSessions}
          pagination={{ pageSize: 8 }}
          columns={[
            {
              title: "Adapter",
              dataIndex: "adapter",
              width: 110,
              render: (adapter: string) => <Tag color="geekblue">{adapter}</Tag>,
            },
            {
              title: "Title",
              dataIndex: "title",
              ellipsis: true,
            },
            {
              title: "Updated",
              dataIndex: "datetime",
              width: 160,
            },
            {
              title: "",
              key: "adopt",
              width: 90,
              render: (_, row) => (
                <Button
                  size="small"
                  type="primary"
                  loading={adoptingId === row.id}
                  onClick={() => void handleAdoptSession(row)}
                >
                  Adopt
                </Button>
              ),
            },
          ]}
        />
      </Modal>

      {/* Worker Detail & Timeline Drawer */}
      <Drawer
        title={
          selectedTask
            ? `${selectedTask.name} (${selectedTask.taskId})`
            : t("imGateway.manager.drawerTitle")
        }
        open={Boolean(selectedTask)}
        onClose={() => setSelectedTask(null)}
        width={560}
      >
        {selectedTask && (
          <Space direction="vertical" size={16} style={{ width: "100%" }}>
            <Descriptions size="small" column={1} bordered className={styles.descriptions}>
              <Descriptions.Item label="Status">
                <Tag color={statusColor(selectedTask.status)}>
                  {statusLabel(selectedTask.status)}
                </Tag>
              </Descriptions.Item>
              <Descriptions.Item label="Provider">
                {selectedTask.providerId}
              </Descriptions.Item>
              <Descriptions.Item label="Runner">
                {selectedTask.runnerId} ({selectedTask.adapter})
              </Descriptions.Item>
              {(selectedTask.model || selectedTask.reasoningEffort) && (
                <Descriptions.Item label="Model / Effort">
                  <Space size={6}>
                    {selectedTask.model && <Tag>{selectedTask.model}</Tag>}
                    {selectedTask.reasoningEffort && (
                      <Tag color="purple">{selectedTask.reasoningEffort}</Tag>
                    )}
                  </Space>
                </Descriptions.Item>
              )}
              <Descriptions.Item label="WorkDir">
                <Text code>{selectedTask.workDir}</Text>
              </Descriptions.Item>
              {selectedTask.worktreeBranch && (
                <Descriptions.Item label="Worktree Branch">
                  <Tag icon={<BranchesOutlined />} color="gold">
                    {selectedTask.worktreeBranch}
                  </Tag>
                </Descriptions.Item>
              )}
              {selectedTask.deviceName && (
                <Descriptions.Item label="Remote Device">
                  <Tag icon={<CloudServerOutlined />} color="magenta">
                    {selectedTask.deviceName}
                  </Tag>
                </Descriptions.Item>
              )}
              {selectedTask.progressCardMessageId && (
                <Descriptions.Item label="Feishu Card ID">
                  <Text code>{selectedTask.progressCardMessageId}</Text>
                </Descriptions.Item>
              )}
            </Descriptions>

            {selectedTask.pendingQuestion && (
              <Alert
                type="warning"
                showIcon
                message={t("imGateway.manager.pendingDecision")}
                description={
                  <Space direction="vertical" size={8} style={{ width: "100%" }}>
                    <Text>{selectedTask.pendingQuestion.question}</Text>
                    <Space wrap>
                      {selectedTask.pendingQuestion.options.map((opt, idx) => (
                        <Button
                          key={opt}
                          size="small"
                          type="primary"
                          onClick={() =>
                            void handleAnswerDecision(selectedTask.taskId, idx)
                          }
                        >
                          {opt}
                        </Button>
                      ))}
                    </Space>
                  </Space>
                }
              />
            )}

            {selectedTask.summary && (
              <Card size="small" title="Summary">
                <Text style={{ whiteSpace: "pre-wrap" }}>
                  {selectedTask.summary}
                </Text>
              </Card>
            )}
            {selectedTask.error && (
              <Alert type="error" message={selectedTask.error} />
            )}

            {queuedFollowUps.length > 0 && (
              <Alert
                type="info"
                showIcon
                message={`Queued follow-ups (${queuedFollowUps.length})`}
                description={queuedFollowUps.map((msg, i) => `${i + 1}. ${msg}`).join("\n")}
              />
            )}

            {selectedTask.status !== "archived" && (
              <Space.Compact style={{ width: "100%" }}>
                {selectedTask.status === "running" && (
                  <Select
                    style={{ width: 108 }}
                    value={followUpMode}
                    onChange={setFollowUpMode}
                    options={[
                      { label: "Steer", value: "steer" },
                      { label: "Queue", value: "queue" },
                    ]}
                    data-testid="manager-followup-mode-select"
                  />
                )}
                <Input
                  value={followUpText}
                  onChange={(e) => setFollowUpText(e.target.value)}
                  onPressEnter={() => void handleSendFollowUp()}
                  placeholder={t("imGateway.manager.sendPlaceholder")}
                />
                <Button
                  type="primary"
                  icon={<SendOutlined />}
                  loading={sendingFollowUp}
                  onClick={() => void handleSendFollowUp()}
                >
                  {t("imGateway.manager.sendButton")}
                </Button>
              </Space.Compact>
            )}

            <Card size="small" title="Timeline" loading={drawerLoading}>
              {selectedEvents.length === 0 ? (
                <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />
              ) : (
                <Timeline
                  items={selectedEvents.map((ev) => ({
                    key: ev.id,
                    children: (
                      <div>
                        <Tag>{ev.eventType}</Tag>
                        {ev.title && <Text strong>{ev.title} </Text>}
                        <Text style={{ fontSize: 12, whiteSpace: "pre-wrap" }}>
                          {ev.content}
                        </Text>
                      </div>
                    ),
                  }))}
                />
              )}
            </Card>
          </Space>
        )}
      </Drawer>
    </div>
  );
}
