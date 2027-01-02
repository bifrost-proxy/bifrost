use super::*;
use crate::im_gateway::delivery::{digest, Budget, Intent, Pending, Permit, ToolState, Window};
use bifrost_core::BifrostError;
use serde_json::{json, Value};

enum Failure {
    Limited,
    Expired,
    Oversize,
    Rejected,
    Temporary,
}

impl Failure {
    fn classify(status: u16, response: &Value) -> Option<Self> {
        let error = WeixinProvider::send_error_message(response);
        let description = error.as_deref().unwrap_or_default().to_lowercase();
        if status == 429
            || description.contains("rate limit")
            || description.contains("rate_limit")
            || description.contains("=429:")
        {
            Some(Self::Limited)
        } else if matches!(status, 401 | 403)
            || description.contains("context")
                && (description.contains("expired") || description.contains("invalid"))
        {
            Some(Self::Expired)
        } else if status == 413
            || description.contains("message too long")
            || description.contains("too large")
        {
            Some(Self::Oversize)
        } else if (200..300).contains(&status) && error.is_some() {
            Some(Self::Rejected)
        } else if !(200..300).contains(&status) || !response.is_object() {
            Some(Self::Temporary)
        } else {
            None
        }
    }

    fn reason(&self) -> &'static str {
        match self {
            Self::Limited => "rate limited",
            Self::Expired => "context invalid or expired",
            Self::Oversize => "message too long",
            Self::Temporary | Self::Rejected => "temporary provider failure",
        }
    }
}

impl WeixinProvider {
    pub(crate) fn binding(config: &ImProviderConfig, user: &str) -> String {
        digest(
            json!([
                config.provider_type,
                config.id,
                config.created_at,
                Self::account_id(config),
                Self::base_url(config),
                config.owner_open_id,
                config.secret_ref,
                user
            ])
            .to_string(),
        )
    }

    pub(super) fn budget() -> Budget {
        Budget::configured(
            "BIFROST_WEIXIN",
            Budget {
                limit: 8,
                final_reserve: 2,
                window_secs: 23 * 3600,
            },
        )
    }

    pub(in crate::im_gateway) fn window<T>(
        &self,
        config: &ImProviderConfig,
        user: &str,
        write: bool,
        f: impl FnOnce(&mut Window) -> Result<T>,
    ) -> Result<T> {
        self.context_store
            .as_ref()
            .ok_or_else(|| BifrostError::Storage("encrypted delivery store unavailable".into()))?
            .transaction(&Self::binding(config, user), write, f)
    }

    pub(crate) fn worker_binding(
        &self,
        config: &ImProviderConfig,
        user: &str,
        task: &str,
        register: bool,
    ) -> Result<bool> {
        self.window(config, user, register, |state| {
            if register {
                state.workers.insert(task.to_owned());
            }
            Ok(state.workers.contains(task))
        })
    }

    pub(crate) fn estimate(&self, config: &ImProviderConfig) -> Value {
        let budget = Self::budget();
        let owner = config.owner_open_id.as_deref().unwrap_or_default();
        self.window(config, owner, false, |state| {
            let reason = state.reason(budget, now_ms(), Intent::Proactive);
            Ok(
                json!({"scope":"owner","local_estimate":true,"policy":budget,"attempts":state.used,
                "pending":state.pending.len(),"proactive_block":reason,
                "reserved_tool_finishes":state.tools.values().filter(|state|state.live(now_ms())).count(),
                "active_tasks":state.activity.values().filter(|(until,_)| *until>now_ms()).count(),
                "native_tools":self.native_tools}),
            )
        })
        .unwrap_or_else(|_| json!({"local_estimate":true,"error":"store unavailable"}))
    }

    pub(crate) async fn accept_inbound(
        &self,
        config: &ImProviderConfig,
        update: &mut Value,
    ) -> Result<()> {
        let token = update.as_object_mut().and_then(|obj| {
            let snake = obj.remove("context_token");
            let camel = obj.remove("contextToken");
            snake.or(camel)
        });
        let Some(token) = token.as_ref().and_then(Value::as_str) else {
            return Ok(());
        };
        let Some(user) = Self::sender_field(update) else {
            return Ok(());
        };
        let Some(id) = Self::string_or_number_field(
            update,
            &[
                "message_id",
                "msgid",
                "msg_id",
                "id",
                "new_msg_id",
                "client_msg_id",
            ],
        ) else {
            return Ok(());
        };
        let now = now_ms();
        let at = Self::u64_field(update, &["create_time_ms"])
            .unwrap_or(now)
            .min(now);
        if user.trim().is_empty()
            || user == Self::account_id(config)
            || update
                .get("message_type")
                .is_none_or(|v| v != 1 && v != "1")
            || (Self::message_text(update).trim().is_empty()
                && update
                    .get("item_list")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty))
            || update
                .get("to_user_id")
                .and_then(Value::as_str)
                .is_some_and(|to| !to.is_empty() && to != Self::account_id(config))
            || now - at >= Self::budget().window_secs * 1000
        {
            return Ok(());
        }
        let pending = self.window(config, &user, true, |state| {
            if state.receive(&id, token, at) {
                state.refresh_questions(now, self.question_lookup.get().map(Box::as_ref))?;
                Ok(state.catch_up(now))
            } else {
                Ok(None)
            }
        })?;
        if let Some(job) = pending {
            let target = ImTarget {
                id: "__catch_up__".into(),
                provider_id: config.id.clone(),
                display_name: "Pending results".into(),
                receive_id_type: "open_id".into(),
                receive_id: user,
                default_msg_type: "text".into(),
                enabled: true,
                created_at: 0,
                updated_at: 0,
            };
            match self
                .deliver_text(config, &target, job, true, table::Plan::default())
                .await
            {
                Ok(_) => info!(provider_id=%config.id, "deferred IM delivery confirmed"),
                Err(error) => warn!(provider_id=%config.id,%error,"IM catch-up incomplete"),
            }
        }
        Ok(())
    }

    // Sole iLink sendmessage transport. No raw server error body, context or signed URL in errors.
    async fn post_item(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        permit: &Permit,
        id: &str,
        item: Value,
        run_id: Option<&str>,
    ) -> std::result::Result<SendResult, Failure> {
        let mut msg = json!({"from_user_id":"","to_user_id":target.receive_id,"client_id":id,
            "message_type":2,"message_state":2,"item_list":[item],"context_token":permit.token});
        if let Some(run) = run_id {
            msg["run_id"] = json!(run);
        }
        let token = Self::bot_token(config).map_err(|_| Failure::Expired)?;
        let response = Self::with_common_headers(
            self.http
                .post(format!("{}/ilink/bot/sendmessage", Self::base_url(config))),
            token,
        )
        .json(&json!({"msg":msg,"base_info":{"channel_version":"1.0.3"}}))
        .send()
        .await
        .map_err(|_| Failure::Temporary)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|_| Failure::Temporary)?;
        let response = if bytes.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if let Some(failure) = Failure::classify(status, &response) {
            return Err(failure);
        }
        Ok(SendResult {
            message_id: Self::string_or_number_field(&response, &["message_id", "msgid"])
                .or_else(|| Some(id.to_owned())),
            request_id: Self::string_field(&response, &["request_id"]),
            thread_id: None,
        })
    }

    fn record_failure(state: &mut Window, permit: &Permit, error: &Failure) {
        if matches!(error, Failure::Limited | Failure::Expired) {
            state.block(permit, error.reason());
        }
    }

    pub(super) async fn send_item(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        id: &str,
        mut item: Value,
        progress: Option<&WeixinToolProgress<'_>>,
    ) -> Result<SendResult> {
        Self::bot_token(config)?;
        let key = progress.map(|tool| {
            digest(
                json!([
                    tool.channel_run_id,
                    tool.tool_call_id.unwrap_or(tool.tool_name)
                ])
                .to_string(),
            )
        });
        let starting = progress.is_some_and(|tool| tool.finished_status.is_none());
        let permit = self.window(config, &target.receive_id, true, |state| {
            let now = now_ms();
            let budget = Self::budget();
            let Some(key) = key.as_ref() else {
                return state.reserve(budget, now, Intent::Attachment);
            };
            if starting {
                if state.tools.contains_key(key) {
                    return Err(BifrostError::Config("duplicate tool start".into()));
                }
                state
                    .tools
                    .insert(key.clone(), ToolState::Starting(now + 60_000));
                state.reserve(budget, now, Intent::Tool)
            } else {
                // A lost response can be retried with exactly the same request,
                // never concurrently and never at the expense of the last reply.
                let request = digest(json!([id, item["tool_call_result_item"]]).to_string());
                let (until, intent) = match state.tools.get(key) {
                    Some(ToolState::Active(until)) if *until > now => (*until, Intent::ToolFinish),
                    Some(ToolState::Finishing {
                        until,
                        retry_after,
                        request: expected,
                        created_at,
                    }) if *until > now && *retry_after <= now && *expected == request => {
                        item["create_time_ms"] = json!(*created_at);
                        (*until, Intent::ToolFinishRetry)
                    }
                    _ => {
                        return Err(BifrostError::Config(
                            "unpaired or duplicate tool finish".into(),
                        ))
                    }
                };
                state.tools.insert(
                    key.clone(),
                    ToolState::Finishing {
                        until,
                        retry_after: now + 60_000,
                        request,
                        created_at: item["create_time_ms"].as_u64().unwrap_or(now),
                    },
                );
                state.reserve(budget, now, intent)
            }
        })?;
        let active = self.active_channel_run_id(config, &target.receive_id);
        let label = match item["type"].as_u64() {
            Some(2) => "image",
            Some(4) => "file",
            Some(5) => "video",
            _ => "tool progress",
        };
        match self
            .post_item(
                config,
                target,
                &permit,
                id,
                item,
                progress.map(|p| p.channel_run_id).or(active.as_deref()),
            )
            .await
        {
            Ok(receipt) => {
                if let Some(key) = key.as_ref() {
                    self.window(config, &target.receive_id, true, |state| {
                        state.tools.insert(
                            key.clone(),
                            if starting {
                                ToolState::Active(now_ms() + Self::budget().window_secs * 1000)
                            } else {
                                ToolState::Done
                            },
                        );
                        Ok(())
                    })?;
                }
                Ok(receipt)
            }
            Err(error) => {
                self.window(config, &target.receive_id, true, |state| {
                    if let Some(key) = key.as_ref() {
                        if starting {
                            state.tools.remove(key);
                        } else if let Some(ToolState::Finishing { retry_after, .. }) =
                            state.tools.get_mut(key)
                        {
                            *retry_after = 0;
                        }
                    }
                    Self::record_failure(state, &permit, &error);
                    Ok(())
                })?;

                Err(BifrostError::Network(format!(
                    "weixin send {label} failed: {}",
                    error.reason()
                )))
            }
        }
    }

    // Never queue private plugin data for a later session. An uncertain
    // delivery is final for this selection. Only a definite image rejection
    // can trigger a second (plain text) attempt.
    pub(crate) async fn send_plugin_view(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        id: &str,
        text: &str,
        mut png: Option<Vec<u8>>,
    ) -> (&'static str, Result<SendResult>) {
        let mut retry = false;
        loop {
            let permit = self.window(config, &target.receive_id, true, |state| {
                let budget = Self::budget();
                let now = now_ms();
                if state.reason(budget, now, Intent::Attachment).is_some() {
                    png = None;
                }
                state.reserve(
                    budget,
                    now,
                    if png.is_some() {
                        Intent::Attachment
                    } else {
                        Intent::Final
                    },
                )
            });
            let permit = match permit {
                Ok(p) => p,
                Err(e) => return ("text", Err(e)),
            };
            let media = match png.take() {
                Some(bytes) => self.table_item(config, target, bytes).await,
                None => None,
            };
            let image = media.is_some();
            let kind = if image { "image" } else { "text" };
            let text = if text.len() > 4000 {
                "报表超出消息长度，请在应用中查看。"
            } else {
                text
            };
            let item = media.unwrap_or_else(|| json!({"type":1,"text_item":{"text":text}}));
            let run_id = self.active_channel_run_id(config, &target.receive_id);
            let wire = if retry {
                format!("{id}-text")
            } else {
                id.to_owned()
            };
            match self
                .post_item(config, target, &permit, &wire, item, run_id.as_deref())
                .await
            {
                Ok(receipt) => return (kind, Ok(receipt)),
                Err(Failure::Rejected | Failure::Oversize) if image => retry = true,
                Err(error) => {
                    let _ = self.window(config, &target.receive_id, true, |s| {
                        Self::record_failure(s, &permit, &error);
                        Ok(())
                    });
                    return (kind, Err(BifrostError::Network(error.reason().into())));
                }
            }
        }
    }

    pub(crate) async fn text_intent(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        text: &str,
        id: Option<&str>,
        intent: Intent,
    ) -> Result<SendResult> {
        if config.secret_ref.is_none() && intent == Intent::Proactive {
            return Err(BifrostError::Config(
                "not send-ready: complete QR login first".into(),
            ));
        }
        Self::bot_token(config)?;
        let (text, tables) = Self::render_with_tables(text);
        if text.trim().is_empty() {
            return Err(BifrostError::Config("empty text fallback".into()));
        }
        let id = id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("bifrost-weixin-{}", uuid::Uuid::new_v4()));
        if matches!(intent, Intent::Summary | Intent::Acknowledge) {
            let permit = self.window(config, &target.receive_id, true, |s| {
                s.reserve(Self::budget(), now_ms(), intent)
            })?;
            return match self
                .post_item(
                    config,
                    target,
                    &permit,
                    &id,
                    json!({"type":1,"text_item":{"text":text}}),
                    None,
                )
                .await
            {
                Ok(receipt) => Ok(receipt),
                Err(error) => {
                    self.window(config, &target.receive_id, true, |state| {
                        Self::record_failure(state, &permit, &error);
                        Ok(())
                    })?;
                    Err(BifrostError::Network(error.reason().into()))
                }
            };
        }
        let plan = if matches!(
            intent,
            Intent::Final | Intent::WorkerResult | Intent::Proactive | Intent::Scheduled
        ) && !tables.is_empty()
        {
            let attempts = self.window(config, &target.receive_id, false, |state| {
                Ok(table::Plan::available(state, Self::budget(), now_ms()))
            })?;
            table::Plan::prepare(&id, &text, tables, attempts).await
        } else {
            table::Plan::default()
        };
        self.deliver_text(config, target, Pending::new(&id, text, intent), false, plan)
            .await
    }

    pub(crate) async fn send_worker_decisions(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        id: &str,
        updates: &[crate::im_gateway::delivery::WorkerUpdate],
    ) -> Result<SendResult> {
        Self::bot_token(config)?;
        let mut updates = updates.to_vec();
        for update in &mut updates {
            update.text = Self::render_text_for_weixin(&update.text);
        }
        let text = updates.iter().map(|update| update.text.as_str()).collect();
        let mut job = Pending::new(id, text, Intent::Decision);
        job.updates = updates;
        self.deliver_text(config, target, job, false, table::Plan::default())
            .await
    }

    async fn deliver_text(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        mut job: Pending,
        replay: bool,
        mut plan: table::Plan,
    ) -> Result<SendResult> {
        let budget = Self::budget();
        let user = &target.receive_id;
        let intent = if replay { Intent::CatchUp } else { job.intent };
        let mut first = None;
        let mut split_total = 0;
        let mut chunks_left: usize = 0;
        let mut continuing = false;
        loop {
            // A nested Result lets a deferred attempt commit the encrypted job without
            // ever exposing a successful SendResult to the caller.
            let permit = self.window(config, user, true, |state| {
                if let Some(receipt) = state.delivered(&job) {
                    first = Some(SendResult {
                        message_id: Some(receipt),
                        request_id: None,
                        thread_id: None,
                    });
                    return Ok(Ok(None));
                }
                if state.duplicates_proactive(&job) {
                    first = Some(SendResult {
                        message_id: None,
                        request_id: None,
                        thread_id: None,
                    });
                    return Ok(Ok(None));
                }
                let now = now_ms();
                if let Some(index) = state
                    .pending
                    .iter()
                    .position(|p| p.ids.contains(&job.ids[0]))
                {
                    if state.pending[index].lease_until > now || (!replay && !continuing) {
                        return Ok(Err(BifrostError::DeliveryDeferred(
                            "already pending".into(),
                        )));
                    }
                    job = state.pending.remove(index);
                } else if replay {
                    return Ok(Err(BifrostError::Config("catch-up already claimed".into())));
                }
                if state.token.is_empty() && intent == Intent::Proactive {
                    return Err(BifrostError::Config(
                        "not send-ready: missing inbound context token".into(),
                    ));
                }
                if !replay && job.ids.len() == 1 && !job.attempted {
                    state.promote_proactive(&mut job, now)?;
                }
                // A concurrent send may have consumed the attachment reserve after
                // a prefix was delivered. Leave the remaining table as text.
                if plan.images.contains_key(&job.parts[0].0)
                    && state.reason(budget, now, Intent::Attachment).is_some()
                {
                    plan.images.remove(&job.parts[0].0);
                }
                let attempt = if chunks_left > 0
                    && matches!(intent, Intent::Decision | Intent::LiveDecision)
                {
                    Intent::DecisionPart
                } else {
                    intent
                };
                let use_images =
                    !job.attempted && job.ids.len() == 1 && plan.fits(state, budget, now);
                let result = match state.reserve(budget, now, attempt) {
                    Ok(permit) => {
                        // Only persist the split after acquiring the first permit.
                        // Unattempted catch-up jobs must retain the entire text.
                        if use_images {
                            job.parts = std::mem::take(&mut plan.parts);
                        }
                        job.attempted = true;
                        job.lease_until = now + 60_000;
                        Ok(Some(permit))
                    }
                    Err(error) => Err(BifrostError::DeliveryDeferred(error.to_string())),
                };
                state.pending.push(job.clone());
                Ok(result)
            })??;
            let Some(permit) = permit else {
                return Ok(first.unwrap());
            };
            let (id, text) = &job.parts[0];
            let run_id = if matches!(intent, Intent::Final | Intent::Proactive) {
                self.active_channel_run_id(config, user)
            } else {
                None
            };
            let image = match plan.images.remove(id) {
                Some(bytes) => self.table_item(config, target, bytes).await,
                None => None,
            };
            let sending_image = image.is_some();
            let item = image.unwrap_or_else(|| json!({"type":1,"text_item":{"text":text}}));
            let response = self
                .post_item(config, target, &permit, id, item, run_id.as_deref())
                .await;
            let result = self.window(config, user, true, |state| {
                state.pending.retain(|p| p.ids != job.ids);
                job.lease_until = 0;
                let mut error = None;
                match response {
                    Ok(receipt) => {
                        let (_, sent) = job.parts.pop_front().unwrap();
                        chunks_left = chunks_left.saturating_sub(1);
                        if !job.parts.is_empty() && !job.updates.is_empty() {
                            let payload = sent
                                .split_once("\n\n")
                                .map_or(sent.as_str(), |(_, body)| body);
                            job.advance_updates(payload.len());
                        }
                        first.get_or_insert(receipt);
                        if job.parts.is_empty() {
                            state.confirm(
                                &job,
                                first
                                    .as_ref()
                                    .unwrap()
                                    .message_id
                                    .as_deref()
                                    .unwrap_or_default(),
                            );
                            return Ok(Ok(true));
                        }
                    }
                    // Only a definite rejection permits an immediate text fallback.
                    // An ambiguous send stays queued with its original wire ID.
                    Err(Failure::Rejected | Failure::Oversize) if sending_image => {
                        job.parts[0].0.push_str("-text");
                    }
                    Err(Failure::Oversize) => {
                        let chunks = Self::split_text_messages_for_retry(&job.parts[0].1);
                        if chunks.len() <= 1 || chunks_left > 0 {
                            // A table may already have confirmed pages. Keep its
                            // rejected part and suffix even for explicit sends.
                            let table_part = job.parts[0]
                                .0
                                .strip_prefix(&job.ids[0])
                                .is_some_and(|suffix| suffix.starts_with("-table-"));
                            if job.intent != Intent::Proactive || table_part {
                                state.pending.push(job.clone());
                                return Ok(Err(BifrostError::DeliveryDeferred(
                                    "message too long".into(),
                                )));
                            }
                            let detail = if chunks_left > 0 {
                                format!(
                                    "fallback chunk {}/{} failed: ",
                                    split_total - chunks_left + 1,
                                    split_total
                                )
                            } else {
                                String::new()
                            };
                            return Ok(Err(BifrostError::Network(format!(
                                "{detail}message too long"
                            ))));
                        }
                        split_total = chunks.len();
                        chunks_left = split_total;
                        let (base_id, _) = job.parts.pop_front().unwrap();
                        // Replace only the rejected part, preserving the unsent suffix.
                        for (i, text) in chunks.into_iter().enumerate().rev() {
                            job.parts
                                .push_front((format!("{}-part-{}", base_id, i + 1), text));
                        }
                    }
                    Err(failure) => {
                        Self::record_failure(state, &permit, &failure);
                        error = Some(BifrostError::DeliveryDeferred(failure.reason().into()));
                    }
                }
                state.pending.push(job.clone());
                Ok(error.map_or(Ok(false), Err))
            })??;
            if result {
                return Ok(first.unwrap());
            }
            continuing = true;
        }
    }
}
