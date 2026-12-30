import { useCallback, useEffect, useState } from "react";
import {
  Alert,
  Badge,
  Button,
  Card,
  Descriptions,
  Drawer,
  Empty,
  Form,
  Input,
  InputNumber,
  Modal,
  Popconfirm,
  Select,
  Space,
  Tag,
  Tooltip,
  Typography,
  message,
  theme,
} from "antd";
import ManagerList from "./ManagerList";
import styles from "./Manager.module.css";
import {
  ClockCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  EyeOutlined,
  PauseCircleOutlined,
  PlayCircleOutlined,
  PlusOutlined,
  ReloadOutlined,
  ThunderboltOutlined,
} from "@ant-design/icons";
import * as imGatewayApi from "../../../../api/imGateway";
import type {
  CreateManagerScheduleRequest,
  ImSchedule,
  ImTaskRun,
  ManagerSchedulesSummary,
  ManagerWorkspaceInfo,
} from "../../../../api/imGateway";
import { normalizeApiErrorMessage } from "../../../../api/client";
import { useI18n } from "../../../../i18n";

const { Text, Title } = Typography;

interface ManagerSchedulesSectionProps {
  workspaces: ManagerWorkspaceInfo[];
  providerFilter?: string;
  runnerIds: string[];
  defaultRunnerId?: string;
}

function formatTimestamp(ms?: number): string {
  if (!ms) return "-";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return String(ms);
  }
}

function formatTrigger(schedule: ImSchedule): string {
  const trigger = schedule.trigger;
  if (!trigger) return "-";
  if (trigger.type === "cron") {
    return `${trigger.expr || "-"} (${trigger.timezone || "UTC"})`;
  }
  if (trigger.type === "once") {
    return `Once @ ${formatTimestamp(trigger.run_at)}`;
  }
  if (trigger.type === "interval" && trigger.every_ms) {
    const mins = Math.round(trigger.every_ms / 60000);
    return mins >= 1 && trigger.every_ms % 60000 === 0
      ? `Every ${mins}m`
      : `Every ${trigger.every_ms}ms`;
  }
  return "-";
}

export default function ManagerSchedulesSection({
  workspaces,
  providerFilter,
  runnerIds,
  defaultRunnerId,
}: ManagerSchedulesSectionProps) {
  const { token } = theme.useToken();
  const { t } = useI18n();

  const [schedules, setSchedules] = useState<ImSchedule[]>([]);
  const [summary, setSummary] = useState<ManagerSchedulesSummary | null>(null);
  const [loading, setLoading] = useState(false);

  const [modalOpen, setModalOpen] = useState(false);
  const [editingSchedule, setEditingSchedule] = useState<ImSchedule | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [form] = Form.useForm();
  const triggerType = Form.useWatch("triggerType", form) || "cron";

  const [detailSchedule, setDetailSchedule] = useState<ImSchedule | null>(null);
  const [detailRuns, setDetailRuns] = useState<ImTaskRun[]>([]);
  const [detailLoading, setDetailLoading] = useState(false);

  const loadSchedules = useCallback(
    async (silent = false) => {
      if (!silent) setLoading(true);
      try {
        const res = await imGatewayApi.listManagerSchedules({
          providerId: providerFilter,
        });
        setSchedules(res.schedules || []);
        setSummary(res.summary || null);
      } catch (err) {
        if (!silent) {
          message.error(
            normalizeApiErrorMessage(err, "Failed to load Manager schedules"),
          );
        }
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [providerFilter],
  );

  useEffect(() => {
    void loadSchedules();
    const timer = window.setInterval(() => void loadSchedules(true), 10000);
    return () => window.clearInterval(timer);
  }, [loadSchedules]);

  const openDetail = useCallback(async (schedule: ImSchedule) => {
    setDetailSchedule(schedule);
    setDetailLoading(true);
    try {
      const res = await imGatewayApi.getManagerSchedule(schedule.id);
      setDetailSchedule(res.schedule);
      setDetailRuns(res.runs || []);
    } catch (err) {
      message.error(
        normalizeApiErrorMessage(err, "Failed to load schedule runs"),
      );
      setDetailRuns([]);
    } finally {
      setDetailLoading(false);
    }
  }, []);

  const openCreateModal = () => {
    setEditingSchedule(null);
    form.resetFields();
    form.setFieldsValue({
      providerId: providerFilter || workspaces[0]?.providerId,
      triggerType: "cron",
      cronExpr: "0 9 * * 1-5",
      timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || "Asia/Shanghai",
      everyMinutes: 15,
      delayMinutes: 30,
      sessionMode: "isolated_manager",
      deliveryMode: "auto",
      misfirePolicy: "skip",
      runnerId: defaultRunnerId || runnerIds[0],
      maxConsecutiveFailures: 5,
      timeoutSecs: 300,
    });
    setModalOpen(true);
  };

  const openEditModal = (schedule: ImSchedule) => {
    setEditingSchedule(schedule);
    form.resetFields();
    form.setFieldsValue({
      name: schedule.name,
      providerId: schedule.message_channel?.provider_id,
      triggerType: schedule.trigger.type,
      cronExpr: schedule.trigger.expr || "0 9 * * 1-5",
      timezone: schedule.trigger.timezone || "Asia/Shanghai",
      everyMinutes: schedule.trigger.every_ms
        ? Math.max(1, Math.round(schedule.trigger.every_ms / 60000))
        : 15,
      runAtInput: schedule.trigger.run_at
        ? new Date(schedule.trigger.run_at).toISOString()
        : "",
      prompt: schedule.manager?.prompt || "",
      sessionMode: schedule.manager?.session_mode || "manager_session",
      deliveryMode: schedule.manager?.delivery_mode || "auto",
      misfirePolicy:
        schedule.misfire_policy ||
        (schedule.trigger.type === "once" ? "coalesce_one" : "skip"),
      runnerId: schedule.manager?.runner_id,
      model: schedule.manager?.model,
      reasoningEffort: schedule.manager?.reasoning_effort,
      maxRuns: schedule.max_runs,
      maxConsecutiveFailures: schedule.max_consecutive_failures ?? 5,
      timeoutSecs: Math.max(5, Math.round((schedule.timeout_ms || 300000) / 1000)),
      checkCmd: schedule.manager?.preflight?.script_text || "",
      checkScriptFile: schedule.manager?.preflight?.script_file || "",
      checkTimeoutSecs: schedule.manager?.preflight?.timeout_ms
        ? Math.max(1, Math.round(schedule.manager.preflight.timeout_ms / 1000))
        : undefined,
    });
    setModalOpen(true);
  };

  const buildTriggerFromForm = (values: Record<string, unknown>): ImSchedule["trigger"] => {
    if (values.triggerType === "cron") {
      return {
        type: "cron",
        expr: String(values.cronExpr || "").trim(),
        timezone: String(values.timezone || "UTC").trim(),
      };
    }
    if (values.triggerType === "interval") {
      const minutes = Number(values.everyMinutes || 15);
      return {
        type: "interval",
        every_ms: Math.max(1, minutes) * 60_000,
      };
    }
    const runAtRaw = String(values.runAtInput || "").trim();
    if (runAtRaw) {
      const parsedMs = /^\d+$/.test(runAtRaw)
        ? Number(runAtRaw)
        : Date.parse(runAtRaw);
      if (Number.isFinite(parsedMs) && parsedMs > 0) {
        return { type: "once", run_at: parsedMs };
      }
    }
    const delayMinutes = Number(values.delayMinutes || 30);
    return {
      type: "once",
      run_at: Date.now() + Math.max(1, delayMinutes) * 60_000,
    };
  };

  const handleSubmit = async () => {
    try {
      const values = await form.validateFields();
      const trigger = buildTriggerFromForm(values);
      setSubmitting(true);

      const trimmedCheckCmd = String(values.checkCmd || "").trim();
      const trimmedCheckFile = String(values.checkScriptFile || "").trim();
      const checkTimeoutSecs =
        typeof values.checkTimeoutSecs === "number" && values.checkTimeoutSecs > 0
          ? values.checkTimeoutSecs
          : undefined;

      if (editingSchedule) {
        const patchPayload: Record<string, unknown> = {
          name: values.name,
          prompt: values.prompt,
          trigger,
          sessionMode: values.sessionMode,
          deliveryMode: values.deliveryMode,
          misfirePolicy: values.misfirePolicy,
          runnerId: values.runnerId || null,
          model: values.model || null,
          reasoningEffort: values.reasoningEffort || null,
          maxRuns: values.maxRuns ?? null,
          maxConsecutiveFailures: values.maxConsecutiveFailures ?? null,
          timeout_ms: Number(values.timeoutSecs || 300) * 1000,
        };
        if (trimmedCheckCmd) {
          patchPayload.checkCmd = trimmedCheckCmd;
          if (checkTimeoutSecs) patchPayload.checkTimeoutSecs = checkTimeoutSecs;
        } else if (trimmedCheckFile) {
          patchPayload.checkScriptFile = trimmedCheckFile;
          if (checkTimeoutSecs) patchPayload.checkTimeoutSecs = checkTimeoutSecs;
        } else if (editingSchedule.manager?.preflight) {
          patchPayload.clearCheck = true;
        }
        await imGatewayApi.updateManagerSchedule(editingSchedule.id, patchPayload);
        message.success(t("imGateway.managerSchedules.updated"));
        setModalOpen(false);
        await loadSchedules(true);
        return;
      }

      const payload: CreateManagerScheduleRequest = {
        name: values.name,
        providerId: values.providerId,
        trigger,
        prompt: values.prompt,
        sessionMode: values.sessionMode,
        deliveryMode: values.deliveryMode,
        misfirePolicy: values.misfirePolicy,
        runnerId: values.runnerId || undefined,
        model: values.model || undefined,
        reasoningEffort: values.reasoningEffort || undefined,
        maxRuns: values.maxRuns || undefined,
        maxConsecutiveFailures: values.maxConsecutiveFailures,
        checkCmd: trimmedCheckCmd || undefined,
        checkTimeoutSecs: trimmedCheckCmd ? checkTimeoutSecs : undefined,
        timeoutMs: Number(values.timeoutSecs || 300) * 1000,
        idempotencyKey: `webui:${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
      };

      const preview = await imGatewayApi.previewManagerSchedule(payload);
      Modal.confirm({
        title: t("imGateway.managerSchedules.previewTitle"),
        width: 560,
        content: (
          <Space direction="vertical" size={10} style={{ width: "100%" }}>
            {preview.warnings?.map((w) => (
              <Alert key={w} type="warning" showIcon message={w} />
            ))}
            <Descriptions size="small" bordered column={1}>
              <Descriptions.Item label="Name">
                {preview.schedule.name}
              </Descriptions.Item>
              <Descriptions.Item label="Provider">
                {preview.schedule.message_channel?.provider_id || "-"}
              </Descriptions.Item>
              <Descriptions.Item label="Trigger">
                {formatTrigger(preview.schedule)}
              </Descriptions.Item>
              <Descriptions.Item label="Mode / Delivery">
                {preview.schedule.manager?.session_mode || "manager_session"} ·{" "}
                {preview.schedule.manager?.delivery_mode || "auto"}
              </Descriptions.Item>
              {preview.schedule.manager?.preflight && (
                <Descriptions.Item label="Preflight Check">
                  <Text code style={{ fontSize: 12 }}>
                    {preview.schedule.manager.preflight.script_text ||
                      preview.schedule.manager.preflight.script_file}
                  </Text>
                </Descriptions.Item>
              )}
              <Descriptions.Item label="Upcoming Runs">
                {(preview.upcoming_run_times || [])
                  .map((ts) => formatTimestamp(ts))
                  .join(" / ") || "-"}
              </Descriptions.Item>
            </Descriptions>
          </Space>
        ),
        onOk: async () => {
          await imGatewayApi.createManagerSchedule(payload);
          message.success(t("imGateway.managerSchedules.created"));
          setModalOpen(false);
          await loadSchedules(true);
        },
      });
    } catch (err) {
      if (err && typeof err === "object" && "errorFields" in err) {
        return;
      }
      message.error(
        normalizeApiErrorMessage(err, "Failed to save Manager schedule"),
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handlePause = async (schedule: ImSchedule) => {
    try {
      await imGatewayApi.pauseManagerSchedule(schedule.id);
      message.success(t("imGateway.managerSchedules.paused"));
      await loadSchedules(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to pause schedule"));
    }
  };

  const handleResume = async (schedule: ImSchedule) => {
    try {
      await imGatewayApi.resumeManagerSchedule(schedule.id);
      message.success(t("imGateway.managerSchedules.resumed"));
      await loadSchedules(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to resume schedule"));
    }
  };

  const handleRunNow = async (schedule: ImSchedule) => {
    try {
      await imGatewayApi.runManagerSchedule(schedule.id);
      message.success(t("imGateway.managerSchedules.triggered"));
      await loadSchedules(true);
      await openDetail(schedule);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to trigger schedule"));
    }
  };

  const handleDelete = async (schedule: ImSchedule) => {
    try {
      await imGatewayApi.deleteManagerSchedule(schedule.id);
      message.success(t("imGateway.managerSchedules.deleted"));
      if (detailSchedule?.id === schedule.id) {
        setDetailSchedule(null);
      }
      await loadSchedules(true);
    } catch (err) {
      message.error(normalizeApiErrorMessage(err, "Failed to delete schedule"));
    }
  };

  return (
    <>
      <Card
        size="small"
        className={styles.section}
        data-testid="manager-schedules-card"
      >
        <div className={styles.toolbar}>
          <div className={styles.heading}>
            <ClockCircleOutlined style={{ color: token.colorPrimary }} />
            <Title level={5} style={{ margin: 0 }}>
              {t("imGateway.managerSchedules.title")}
            </Title>
            <Badge
              count={
                summary?.active ?? schedules.filter((s) => s.enabled).length
              }
              showZero
              color={token.colorPrimary}
            />
            {summary && summary.autoPaused > 0 && (
              <Tag color="error">
                {t("imGateway.managerSchedules.autoPausedBadge")}:{" "}
                {summary.autoPaused}
              </Tag>
            )}
          </div>
          <div className={styles.actions}>
            <Button
              size="small"
              icon={<ReloadOutlined />}
              onClick={() => void loadSchedules()}
            >
              {t("imGateway.manager.refresh")}
            </Button>
            <Button
              size="small"
              type="primary"
              icon={<PlusOutlined />}
              onClick={openCreateModal}
              data-testid="manager-schedule-create-btn"
            >
              {t("imGateway.managerSchedules.add")}
            </Button>
          </div>
        </div>

        <ManagerList
          key={providerFilter}
          testId="manager-schedules-table"
          items={schedules}
          loading={loading}
          pageSize={10}
          rowKey={(record) => record.id}
          empty={t("imGateway.managerSchedules.empty")}
          render={(record) => {
            const badge = record.enabled
              ? { color: "success", label: t("imGateway.manager.active") }
              : record.auto_paused_reason
                ? {
                    color: "error",
                    label: t("imGateway.managerSchedules.autoPausedBadge"),
                  }
                : { color: "default", label: t("imGateway.manager.paused") };
            return (
              <>
                <div className={styles.content}>
                  <div className={styles.heading}>
                    <Tag color={badge.color}>{badge.label}</Tag>
                    <strong className={styles.clip} title={record.name}>
                      {record.name}
                    </strong>
                  </div>
                  <div className={styles.metadata}>
                    <code className={styles.clip} title={record.id}>
                      {record.id}
                    </code>
                    <span
                      className={styles.clip}
                      title={record.message_channel?.provider_id}
                    >
                      {record.message_channel?.provider_id}
                    </span>
                    <span>{record.trigger.type}</span>
                    {record.manager?.session_mode === "isolated_manager" && (
                      <span>isolated</span>
                    )}
                    {record.manager?.preflight && <span>preflight</span>}
                    <span>{record.manager?.delivery_mode || "auto"}</span>
                  </div>
                </div>
                <div className={styles.context}>
                  <div className={styles.clip} title={formatTrigger(record)}>
                    {formatTrigger(record)}
                  </div>
                  <div>
                    {t("imGateway.manager.nextRun")}{" "}
                    {formatTimestamp(record.next_run_at)}
                  </div>
                  <div>
                    {t("imGateway.manager.runs")} {record.run_count || 0}
                    {record.max_runs ? ` / ${record.max_runs}` : ""}
                    {!!record.consecutive_failures &&
                      ` · ${t("imGateway.manager.status.failed")} ${record.consecutive_failures}`}
                  </div>
                </div>
                <div className={styles.actions}>
                  <Tooltip title={t("imGateway.manager.actionLogs")}>
                    <Button
                      aria-label={t("imGateway.manager.actionLogs")}
                      size="small"
                      icon={<EyeOutlined />}
                      onClick={() => void openDetail(record)}
                    />
                  </Tooltip>
                  <Tooltip title={t("imGateway.manager.runNow")}>
                    <Button
                      aria-label={t("imGateway.manager.runNow")}
                      size="small"
                      icon={<ThunderboltOutlined />}
                      onClick={() => void handleRunNow(record)}
                    />
                  </Tooltip>
                  {record.enabled ? (
                    <Tooltip title={t("imGateway.manager.pause")}>
                      <Button
                        aria-label={t("imGateway.manager.pause")}
                        size="small"
                        icon={<PauseCircleOutlined />}
                        onClick={() => void handlePause(record)}
                      />
                    </Tooltip>
                  ) : (
                    <Tooltip title={t("imGateway.manager.resume")}>
                      <Button
                        aria-label={t("imGateway.manager.resume")}
                        size="small"
                        icon={<PlayCircleOutlined />}
                        onClick={() => void handleResume(record)}
                      />
                    </Tooltip>
                  )}
                  <Tooltip title={t("imGateway.manager.edit")}>
                    <Button
                      aria-label={t("imGateway.manager.edit")}
                      size="small"
                      icon={<EditOutlined />}
                      onClick={() => openEditModal(record)}
                    />
                  </Tooltip>
                  <Popconfirm
                    title={t("imGateway.manager.deleteSchedule")}
                    onConfirm={() => void handleDelete(record)}
                  >
                    <Button
                      aria-label={t("common.delete")}
                      type="text"
                      size="small"
                      danger
                      icon={<DeleteOutlined />}
                    />
                  </Popconfirm>
                </div>
              </>
            );
          }}
        />
      </Card>

      <Modal
        title={
          editingSchedule
            ? t("imGateway.managerSchedules.editModalTitle")
            : t("imGateway.managerSchedules.modalTitle")
        }
        open={modalOpen}
        onCancel={() => setModalOpen(false)}
        onOk={() => void handleSubmit()}
        confirmLoading={submitting}
        width={640}
      >
        <Form form={form} layout="vertical">
          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="name"
              label={t("imGateway.manager.nameLabel")}
              rules={[{ required: true }]}
              style={{ flex: 2 }}
            >
              <Input placeholder="e.g. Morning PR & CI Digest" />
            </Form.Item>
            <Form.Item
              name="providerId"
              label={t("imGateway.manager.colProvider")}
              rules={[{ required: true }]}
              style={{ flex: 1 }}
            >
              <Select
                disabled={Boolean(editingSchedule)}
                options={workspaces.map((ws) => ({
                  label: ws.displayName || ws.providerId,
                  value: ws.providerId,
                }))}
              />
            </Form.Item>
          </Space>

          <Form.Item
            name="triggerType"
            label="Trigger Type"
            rules={[{ required: true }]}
          >
            <Select
              options={[
                {
                  value: "cron",
                  label: t("imGateway.managerSchedules.triggerCron"),
                },
                {
                  value: "once",
                  label: t("imGateway.managerSchedules.triggerOnce"),
                },
                {
                  value: "interval",
                  label: t("imGateway.managerSchedules.triggerInterval"),
                },
              ]}
            />
          </Form.Item>

          {triggerType === "cron" && (
            <Space size={12} style={{ display: "flex" }}>
              <Form.Item
                name="cronExpr"
                label="Cron Expression"
                rules={[{ required: true }]}
                style={{ flex: 2 }}
              >
                <Input placeholder="0 9 * * 1-5" />
              </Form.Item>
              <Form.Item
                name="timezone"
                label="IANA Timezone"
                rules={[{ required: true }]}
                style={{ flex: 1 }}
              >
                <Input placeholder="Asia/Shanghai" />
              </Form.Item>
            </Space>
          )}

          {triggerType === "interval" && (
            <Form.Item
              name="everyMinutes"
              label="Interval (minutes, min 1)"
              rules={[{ required: true }]}
            >
              <InputNumber min={1} style={{ width: "100%" }} />
            </Form.Item>
          )}

          {triggerType === "once" && (
            <Space size={12} style={{ display: "flex" }}>
              <Form.Item
                name="delayMinutes"
                label={t("imGateway.managerSchedules.delayMinutesLabel")}
                style={{ flex: 1 }}
              >
                <InputNumber min={1} style={{ width: "100%" }} />
              </Form.Item>
              <Form.Item
                name="runAtInput"
                label={t("imGateway.managerSchedules.runAtLabel")}
                style={{ flex: 2 }}
              >
                <Input placeholder="Optional RFC3339 e.g. 2026-12-25T17:00:00+08:00" />
              </Form.Item>
            </Space>
          )}

          <Form.Item
            name="prompt"
            label={t("imGateway.manager.promptLabel")}
            rules={[{ required: true }]}
          >
            <Input.TextArea
              rows={4}
              placeholder="Instructions for Agent Manager when woken up..."
            />
          </Form.Item>

          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="checkCmd"
              label={t("imGateway.managerSchedules.preflightCmdLabel")}
              extra={
                editingSchedule?.manager?.preflight?.script_file
                  ? `Active script file: ${editingSchedule.manager.preflight.script_file}`
                  : undefined
              }
              style={{ flex: 3 }}
            >
              <Input
                placeholder={t("imGateway.managerSchedules.preflightCmdPlaceholder")}
              />
            </Form.Item>
            <Form.Item
              name="checkTimeoutSecs"
              label={t("imGateway.managerSchedules.preflightTimeoutLabel")}
              style={{ flex: 1 }}
            >
              <InputNumber min={1} max={600} placeholder="60" style={{ width: "100%" }} />
            </Form.Item>
          </Space>
          <Form.Item name="checkScriptFile" hidden>
            <Input />
          </Form.Item>

          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="sessionMode"
              label={t("imGateway.managerSchedules.sessionModeLabel")}
              style={{ flex: 1 }}
            >
              <Select
                options={[
                  {
                    value: "isolated_manager",
                    label: t("imGateway.managerSchedules.sessionIsolated"),
                  },
                  {
                    value: "manager_session",
                    label: t("imGateway.managerSchedules.sessionManager"),
                  },
                ]}
              />
            </Form.Item>
            <Form.Item
              name="deliveryMode"
              label={t("imGateway.managerSchedules.deliveryModeLabel")}
              style={{ flex: 1 }}
            >
              <Select
                options={[
                  {
                    value: "auto",
                    label: t("imGateway.managerSchedules.deliveryAuto"),
                  },
                  {
                    value: "always",
                    label: t("imGateway.managerSchedules.deliveryAlways"),
                  },
                  {
                    value: "on_failure_only",
                    label: t("imGateway.managerSchedules.deliveryOnFailureOnly"),
                  },
                  {
                    value: "silent",
                    label: t("imGateway.managerSchedules.deliverySilent"),
                  },
                ]}
              />
            </Form.Item>
          </Space>

          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="misfirePolicy"
              label={t("imGateway.managerSchedules.misfireLabel")}
              style={{ flex: 1 }}
            >
              <Select
                options={[
                  {
                    value: "skip",
                    label: t("imGateway.managerSchedules.misfireSkip"),
                  },
                  {
                    value: "coalesce_one",
                    label: t("imGateway.managerSchedules.misfireCoalesce"),
                  },
                ]}
              />
            </Form.Item>
            <Form.Item name="runnerId" label="Runner" style={{ flex: 1 }}>
              <Select
                allowClear
                options={runnerIds.map((id) => ({ label: id, value: id }))}
              />
            </Form.Item>
          </Space>

          <Space size={12} style={{ display: "flex" }}>
            <Form.Item name="model" label="Model Override" style={{ flex: 1 }}>
              <Input placeholder="Optional lightweight model" />
            </Form.Item>
            <Form.Item
              name="reasoningEffort"
              label="Effort"
              style={{ flex: 1 }}
            >
              <Select
                allowClear
                options={["low", "medium", "high", "xhigh"].map((e) => ({
                  label: e,
                  value: e,
                }))}
              />
            </Form.Item>
          </Space>

          <Space size={12} style={{ display: "flex" }}>
            <Form.Item
              name="maxRuns"
              label={t("imGateway.managerSchedules.maxRunsLabel")}
              style={{ flex: 1 }}
            >
              <InputNumber min={1} style={{ width: "100%" }} />
            </Form.Item>
            <Form.Item
              name="maxConsecutiveFailures"
              label={t("imGateway.managerSchedules.maxFailuresLabel")}
              style={{ flex: 1 }}
            >
              <InputNumber min={0} max={100} style={{ width: "100%" }} />
            </Form.Item>
            <Form.Item
              name="timeoutSecs"
              label="Timeout (s)"
              style={{ flex: 1 }}
            >
              <InputNumber min={5} max={3600} style={{ width: "100%" }} />
            </Form.Item>
          </Space>
        </Form>
      </Modal>

      <Drawer
        title={t("imGateway.managerSchedules.drawerTitle")}
        open={Boolean(detailSchedule)}
        onClose={() => setDetailSchedule(null)}
        width={620}
      >
        {detailSchedule && (
          <Space direction="vertical" size={16} style={{ width: "100%" }}>
            {detailSchedule.auto_paused_reason && (
              <Alert
                type="error"
                showIcon
                message={t("imGateway.managerSchedules.autoPausedBadge")}
                description={detailSchedule.auto_paused_reason}
              />
            )}
            <Descriptions size="small" bordered column={1}>
              <Descriptions.Item label="ID">
                <Text code>{detailSchedule.id}</Text>
              </Descriptions.Item>
              <Descriptions.Item label="Trigger">
                {formatTrigger(detailSchedule)}
              </Descriptions.Item>
              <Descriptions.Item label="Session / Delivery">
                {detailSchedule.manager?.session_mode || "manager_session"} ·{" "}
                {detailSchedule.manager?.delivery_mode || "auto"}
              </Descriptions.Item>
              <Descriptions.Item label="Next Run">
                {formatTimestamp(detailSchedule.next_run_at)}
              </Descriptions.Item>
              {detailSchedule.manager?.preflight && (
                <Descriptions.Item label="Preflight Check">
                  <Space direction="vertical" size={2}>
                    <Text code style={{ fontSize: 12, whiteSpace: "pre-wrap" }}>
                      {detailSchedule.manager.preflight.script_text ||
                        detailSchedule.manager.preflight.script_file}
                    </Text>
                    {detailSchedule.manager.preflight.timeout_ms && (
                      <Text type="secondary" style={{ fontSize: 11 }}>
                        timeout: {Math.round(detailSchedule.manager.preflight.timeout_ms / 1000)}s
                      </Text>
                    )}
                  </Space>
                </Descriptions.Item>
              )}
              <Descriptions.Item label="Prompt">
                <Text style={{ whiteSpace: "pre-wrap" }}>
                  {detailSchedule.manager?.prompt || "-"}
                </Text>
              </Descriptions.Item>
            </Descriptions>

            <Card size="small" title="Run History" loading={detailLoading}>
              {detailRuns.length === 0 ? (
                <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} />
              ) : (
                <Space direction="vertical" size={8} style={{ width: "100%" }}>
                  {[...detailRuns].reverse().map((run) => (
                    <Card key={run.run_id} size="small">
                      <Space wrap size={6}>
                        <Tag
                          color={
                            run.status === "success"
                              ? "success"
                              : run.status === "failed" ||
                                  run.status === "timeout"
                                ? "error"
                                : "default"
                          }
                        >
                          {run.status}
                        </Tag>
                        {run.delivery_status && (
                          <Tag color="blue">{run.delivery_status}</Tag>
                        )}
                        {run.misfired && <Tag color="warning">misfired</Tag>}
                        <Text type="secondary" style={{ fontSize: 12 }}>
                          {formatTimestamp(run.started_at)} ·{" "}
                          {run.duration_ms ?? 0}ms
                        </Text>
                      </Space>
                      {run.agent_final_response && (
                        <div style={{ marginTop: 8 }}>
                          <Text
                            style={{ fontSize: 12, whiteSpace: "pre-wrap" }}
                          >
                            {run.agent_final_response}
                          </Text>
                        </div>
                      )}
                      {run.error && (
                        <Alert
                          style={{ marginTop: 8 }}
                          type="error"
                          message={run.error}
                        />
                      )}
                    </Card>
                  ))}
                </Space>
              )}
            </Card>
          </Space>
        )}
      </Drawer>
    </>
  );
}
