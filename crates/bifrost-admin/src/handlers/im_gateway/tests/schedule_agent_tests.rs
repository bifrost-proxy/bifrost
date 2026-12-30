use super::{
    super::*, fake_external_runner_codex_thread_command, fake_external_runner_override_command,
    fake_external_runner_prompt_check_command, fake_external_runner_workdir_command, test_provider,
    EnvGuard,
};

#[test]
pub(super) fn normalize_schedule_trims_channel_and_rejects_missing_agent_channel() {
    let mut schedule = ImSchedule {
        id: String::new(),
        name: "Trim channel".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: "  feishu-main  ".to_string(),
            target_id: "  owner-open-id  ".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "Summarize".to_string(),
            runner_id: Some("codex".to_string()),
            ..Default::default()
        }),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };

    crate::im_gateway::schedule_tools::normalize_schedule(&mut schedule).expect("valid schedule");
    let channel = schedule.message_channel.as_ref().expect("message channel");
    assert_eq!(channel.provider_id, "feishu-main");
    assert_eq!(channel.target_id, "owner-open-id");
    assert!(!schedule.id.is_empty());

    schedule.message_channel = None;
    assert_eq!(
        crate::im_gateway::schedule_tools::normalize_schedule(&mut schedule),
        Err("schedule requires message_channel".to_string())
    );
}

#[test]
pub(super) fn schedule_run_state_counts_only_execution_failures() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let service = ImGatewayService::new(temp_dir.path());
    let mut schedule = ImSchedule {
        id: "schedule-state".to_string(),
        name: "Schedule state".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: "feishu-main".to_string(),
            target_id: "owner".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::Owner,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Script,
        script: crate::im_gateway::types::TaskScript {
            script_text: Some("echo ok".to_string()),
            ..Default::default()
        },
        agent: None,
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 2,
        auto_paused_reason: None,
        created_at: 1,
        updated_at: 1,
    };
    service
        .schedule_store
        .add(schedule.clone())
        .expect("store schedule");

    let schedule_id = schedule.id.clone();
    let run = |status| crate::im_gateway::types::ImTaskRun {
        run_id: uuid::Uuid::new_v4().to_string(),
        trigger_source: crate::im_gateway::types::TriggerSource::Schedule,
        route_id: None,
        schedule_id: Some(schedule_id.clone()),
        provider_id: None,
        target_id: None,
        status,
        started_at: 10,
        ended_at: Some(11),
        duration_ms: Some(1),
        exit_code: None,
        input_preview: None,
        stdout_preview: None,
        stderr_preview: None,
        stdout_digest: None,
        stderr_digest: None,
        error: None,
        task_type: Some(crate::im_gateway::types::ScheduleTaskType::Script),
        runner_id: None,
        agent_final_response: None,
        agent_tool_calls: Vec::new(),
        agent_plan_steps: None,
        delivery_status: None,
        misfired: None,
        scheduled_for_at: None,
    };

    update_schedule_run_state(
        &service,
        &schedule,
        &run(crate::im_gateway::types::TaskRunStatus::Rejected),
    );
    assert_eq!(
        service
            .schedule_store
            .get(&schedule.id)
            .unwrap()
            .consecutive_failures,
        2
    );

    update_schedule_run_state(
        &service,
        &schedule,
        &run(crate::im_gateway::types::TaskRunStatus::Failed),
    );
    schedule = service.schedule_store.get(&schedule.id).unwrap();
    assert_eq!(schedule.consecutive_failures, 3);

    update_schedule_run_state(
        &service,
        &schedule,
        &run(crate::im_gateway::types::TaskRunStatus::Success),
    );
    assert_eq!(
        service
            .schedule_store
            .get(&schedule.id)
            .unwrap()
            .consecutive_failures,
        0
    );
}

#[test]
pub(super) fn schedule_patch_merges_agent_adapter_config_without_dropping_prompt() {
    let mut schedule = ImSchedule {
        id: "schedule-patch".to_string(),
        name: "Schedule Patch".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: "feishu-main".to_string(),
            target_id: "target-main".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "Original prompt".to_string(),
            runner_id: Some("codex".to_string()),
            session_key: Some("stable-session".to_string()),
            adapter_config: Some(crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                model: Some("gpt-old".to_string()),
                sandbox: Some("read-only".to_string()),
                env: std::collections::BTreeMap::from([(
                    "BASE_ENV".to_string(),
                    "runner".to_string(),
                )]),
                ..Default::default()
            }),
            ..Default::default()
        }),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };

    apply_schedule_patch(
        &mut schedule,
        &serde_json::json!({
            "agent": {
                "adapter_config": {
                    "model": "gpt-new",
                    "reasoningEffort": "high",
                    "dangerouslyBypassHookTrust": true,
                    "strictConfig": true,
                    "oss": true,
                    "localProvider": "ollama",
                    "outputSchema": "/tmp/schema.json",
                    "color": "never"
                }
            }
        }),
    );

    let agent = schedule.agent.expect("agent retained");
    assert_eq!(agent.prompt, "Original prompt");
    assert_eq!(agent.runner_id.as_deref(), Some("codex"));
    assert_eq!(agent.session_key.as_deref(), Some("stable-session"));
    let adapter_config = agent.adapter_config.expect("adapter config updated");
    assert_eq!(adapter_config.model.as_deref(), Some("gpt-new"));
    assert_eq!(adapter_config.sandbox.as_deref(), Some("read-only"));
    assert_eq!(
        adapter_config.env.get("BASE_ENV").map(String::as_str),
        Some("runner")
    );
    assert_eq!(adapter_config.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(adapter_config.dangerously_bypass_hook_trust, Some(true));
    assert_eq!(adapter_config.strict_config, Some(true));
    assert_eq!(adapter_config.oss, Some(true));
    assert_eq!(adapter_config.local_provider.as_deref(), Some("ollama"));
    assert_eq!(
        adapter_config.output_schema.as_deref(),
        Some("/tmp/schema.json")
    );
    assert_eq!(adapter_config.color.as_deref(), Some("never"));
}

#[tokio::test(flavor = "current_thread")]
pub(super) async fn schedule_agent_can_run_selected_external_runner_with_initial_prompt() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let _env_guard = EnvGuard::set_data_dir(temp_dir.path());
    let service = ImGatewayService::new(temp_dir.path());

    let provider = test_provider();
    service
        .provider_store
        .add(provider.clone())
        .expect("add provider");
    service
        .target_store
        .add(ImTarget {
            id: "target-main".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Target Main".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: "ou-target".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .expect("add target");

    let (prompt_executable, prompt_args) = fake_external_runner_prompt_check_command();
    let mut external_cli_config =
        crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    external_cli_config.runners.insert(
        "chatgpt-test".to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            enabled: false,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                executable: Some(prompt_executable),
                args: prompt_args,
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: crate::im_gateway::external_cli::ExternalCliDeliveryMode::FinalReply,
        },
    );
    service
        .external_cli_config_store
        .save(external_cli_config)
        .expect("save external config");

    let schedule = ImSchedule {
        id: "schedule-runner".to_string(),
        name: "Schedule Runner".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: provider.id.clone(),
            target_id: "target-main".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "TASK_MARKER".to_string(),
            runner_id: Some("chatgpt-test".to_string()),
            initial_prompt: Some("INIT_MARKER".to_string()),
            session_key: Some("schedule-runner-test".to_string()),
            work_dir: None,
            system_prompt: None,
            adapter_config: None,
            conversation_ref: None,
        }),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };

    let run = execute_schedule_once(
        &service,
        &schedule,
        "run-selected-runner".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
    )
    .await;

    assert_eq!(
        run.status,
        crate::im_gateway::types::TaskRunStatus::Success,
        "error={:?}, stdout={:?}, final_response={:?}",
        run.error,
        run.stdout_preview,
        run.agent_final_response
    );
    assert_eq!(run.runner_id.as_deref(), Some("chatgpt-test"));
    assert_eq!(run.provider_id.as_deref(), Some("feishu-main"));
    assert_eq!(run.target_id.as_deref(), Some("target-main"));
    assert!(run
        .input_preview
        .as_deref()
        .unwrap_or_default()
        .contains("INIT_MARKER"));
    assert!(run
        .input_preview
        .as_deref()
        .unwrap_or_default()
        .contains("TASK_MARKER"));
    assert_eq!(
        run.agent_final_response.as_deref(),
        Some("SCHEDULE_RUNNER_OK")
    );
}

#[tokio::test(flavor = "current_thread")]
pub(super) async fn schedule_agent_adapter_config_overrides_runner_without_dropping_command() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let _env_guard = EnvGuard::set_data_dir(temp_dir.path());
    let service = ImGatewayService::new(temp_dir.path());

    let provider = test_provider();
    service
        .provider_store
        .add(provider.clone())
        .expect("add provider");
    service
        .target_store
        .add(ImTarget {
            id: "target-main".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Target Main".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: "ou-target".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .expect("add target");

    let mut external_cli_config =
        crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let (override_executable, override_args) = fake_external_runner_override_command();
    external_cli_config.runners.insert(
        "codex-override-test".to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            enabled: false,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                executable: Some(override_executable),
                args: override_args,
                env: std::collections::BTreeMap::from([(
                    "BASE_ENV".to_string(),
                    "runner".to_string(),
                )]),
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: crate::im_gateway::external_cli::ExternalCliDeliveryMode::FinalReply,
        },
    );
    service
        .external_cli_config_store
        .save(external_cli_config)
        .expect("save external config");

    let schedule = ImSchedule {
        id: "schedule-adapter-override".to_string(),
        name: "Schedule Adapter Override".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: provider.id.clone(),
            target_id: "target-main".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "TASK_MARKER".to_string(),
            runner_id: Some("codex-override-test".to_string()),
            initial_prompt: None,
            session_key: Some("schedule-adapter-override".to_string()),
            work_dir: None,
            system_prompt: None,
            adapter_config: Some(crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                model: Some("gpt-schedule".to_string()),
                env: std::collections::BTreeMap::from([(
                    "MODEL_OVERRIDE".to_string(),
                    "gpt-schedule".to_string(),
                )]),
                ..Default::default()
            }),
            conversation_ref: None,
        }),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };

    let run = execute_schedule_once(
        &service,
        &schedule,
        "run-adapter-override".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
    )
    .await;

    assert_eq!(
        run.status,
        crate::im_gateway::types::TaskRunStatus::Success,
        "error={:?}, stdout={:?}, final_response={:?}",
        run.error,
        run.stdout_preview,
        run.agent_final_response
    );
    assert_eq!(run.agent_final_response.as_deref(), Some("OVERRIDE_OK"));
}

#[tokio::test(flavor = "current_thread")]
pub(super) async fn schedule_external_runner_executes_from_configured_work_dir() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let _env_guard = EnvGuard::set_data_dir(temp_dir.path());
    let service = ImGatewayService::new(temp_dir.path());
    let work_dir = temp_dir.path().join("runner-workdir");
    std::fs::create_dir_all(&work_dir).expect("create runner workdir");
    std::fs::write(work_dir.join("expected.marker"), b"ok").expect("write marker");

    let provider = test_provider();
    service
        .provider_store
        .add(provider.clone())
        .expect("add provider");
    service
        .target_store
        .add(ImTarget {
            id: "target-main".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Target Main".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: "ou-target".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .expect("add target");

    let mut external_cli_config =
        crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    let (executable, args) = fake_external_runner_workdir_command();
    external_cli_config.runners.insert(
        "codex-workdir-test".to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            enabled: false,
            adapter: "mock".to_string(),
            instructions: None,
            adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                executable: Some(executable),
                args,
                env: Default::default(),
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: crate::im_gateway::external_cli::ExternalCliDeliveryMode::FinalReply,
        },
    );
    service
        .external_cli_config_store
        .save(external_cli_config)
        .expect("save external config");

    let schedule = ImSchedule {
        id: "schedule-workdir".to_string(),
        name: "Schedule Workdir".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: provider.id.clone(),
            target_id: "target-main".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "TASK_MARKER".to_string(),
            runner_id: Some("codex-workdir-test".to_string()),
            initial_prompt: None,
            session_key: Some("schedule-workdir".to_string()),
            work_dir: Some(work_dir.display().to_string()),
            system_prompt: None,
            adapter_config: None,
            conversation_ref: None,
        }),
        manager: None,
        timeout_ms: 30_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };

    let run = execute_schedule_once(
        &service,
        &schedule,
        "run-workdir".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
    )
    .await;

    assert_eq!(
        run.status,
        crate::im_gateway::types::TaskRunStatus::Success,
        "error={:?}, stdout={:?}, final_response={:?}",
        run.error,
        run.stdout_preview,
        run.agent_final_response
    );
    let response = run.agent_final_response.as_deref().unwrap_or_default();
    assert!(
        response.contains("WORKDIR_OK") && !response.contains("WORKDIR_MISMATCH"),
        "unexpected final response: {response:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
pub(super) async fn schedule_agent_persists_codex_thread_id_for_next_run() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let _env_guard = EnvGuard::set_data_dir(temp_dir.path());
    let service = ImGatewayService::new(temp_dir.path());

    let provider = test_provider();
    service
        .provider_store
        .add(provider.clone())
        .expect("add provider");
    service
        .target_store
        .add(ImTarget {
            id: "target-main".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Target Main".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: "ou-target".to_string(),
            default_msg_type: "text".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .expect("add target");

    let (thread_executable, thread_args) = fake_external_runner_codex_thread_command();
    let mut external_cli_config =
        crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();
    external_cli_config.runners.insert(
        "codex-thread-test".to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            enabled: false,
            adapter: "codex".to_string(),
            instructions: None,
            adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
                executable: Some(thread_executable),
                args: thread_args,
                ..Default::default()
            },
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
            delivery_mode: crate::im_gateway::external_cli::ExternalCliDeliveryMode::FinalReply,
        },
    );
    service
        .external_cli_config_store
        .save(external_cli_config)
        .expect("save external config");

    let schedule = ImSchedule {
        id: "schedule-codex-thread".to_string(),
        name: "Schedule Codex Thread".to_string(),
        enabled: true,
        idempotency_key: None,
        message_channel: Some(crate::im_gateway::types::ImMessageChannelBinding {
            provider_id: provider.id.clone(),
            target_id: "target-main".to_string(),
            target_mode: crate::im_gateway::types::MessageTargetMode::ConfiguredTarget,
        }),
        trigger: crate::im_gateway::types::ScheduleTrigger::Interval { every_ms: 60_000 },
        task_type: crate::im_gateway::types::ScheduleTaskType::Agent,
        script: Default::default(),
        agent: Some(crate::im_gateway::types::ScheduleAgentTask {
            prompt: "TASK_MARKER".to_string(),
            runner_id: Some("codex-thread-test".to_string()),
            initial_prompt: None,
            session_key: Some("schedule-codex-thread".to_string()),
            work_dir: None,
            system_prompt: None,
            adapter_config: None,
            conversation_ref: None,
        }),
        manager: None,
        timeout_ms: 10_000,
        max_output_bytes: 1024,
        concurrency_policy: Default::default(),
        misfire_policy: None,
        misfire_grace_ms: None,
        max_runs: None,
        expires_at: None,
        max_consecutive_failures: None,
        retry: Default::default(),
        next_run_at: None,
        last_run_at: None,
        last_run_id: None,
        last_run_status: None,
        run_count: 0,
        consecutive_failures: 0,
        auto_paused_reason: None,
        created_at: 0,
        updated_at: 0,
    };
    service
        .schedule_store
        .add(schedule.clone())
        .expect("store schedule");

    let run = execute_schedule_once(
        &service,
        &schedule,
        "run-codex-thread".to_string(),
        crate::im_gateway::types::TriggerSource::ManualRun,
    )
    .await;

    assert_eq!(run.status, crate::im_gateway::types::TaskRunStatus::Success);
    assert_eq!(run.agent_final_response.as_deref(), Some("THREAD_OK"));
    let stored = service
        .schedule_store
        .get("schedule-codex-thread")
        .expect("stored schedule");
    let conversation_ref = stored
        .agent
        .expect("agent task")
        .conversation_ref
        .expect("conversation ref");
    assert_eq!(conversation_ref.adapter, "codex");
    assert_eq!(
        conversation_ref.thread_id.as_deref(),
        Some("thread-schedule-1")
    );
}

#[test]
fn schedule_external_run_request_sets_background_priority_and_preserves_it_with_conversation_ref() {
    let settings = crate::im_gateway::external_cli::ExternalCliAgentSettings {
        enabled: true,
        adapter: "codex".to_string(),
        ..Default::default()
    };
    let conv_ref = crate::im_gateway::types::ScheduleConversationRef {
        adapter: "codex".to_string(),
        conversation_id: None,
        thread_id: Some("thread-sched-1".to_string()),
        updated_at: 1,
    };
    let req = super::super::schedules::external_schedule_run_request(
        super::super::schedules::ExternalScheduleRunRequestParams {
            message: "daily check".to_string(),
            provider_id: Some("feishu-main".to_string()),
            session_key: Some("feishu-main:ou_owner".to_string()),
            runner_id: "Codex",
            settings: &settings,
            work_dir: None,
            schedule_id: "sched-1",
            conversation_ref: Some(&conv_ref),
        },
    );
    assert_eq!(
        crate::im_gateway::external_cli::external_cli_queue_priority_for_request(&req),
        crate::im_gateway::external_cli::ExternalCliQueuePriority::Background
    );
    assert_eq!(
        req.params
            .get("threadId")
            .and_then(serde_json::Value::as_str),
        Some("thread-sched-1")
    );
}
