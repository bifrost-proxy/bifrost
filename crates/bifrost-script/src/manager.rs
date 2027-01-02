use crate::{ScriptEngine, ScriptEngineConfig, ScriptType};
use bifrost_storage::UnifiedConfig;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

pub type SharedScriptManager = Arc<RwLock<ScriptManager>>;

pub struct ScriptManager {
    engine: ScriptEngine,
}

impl ScriptManager {
    fn inline_script<'a>(
        script_ref: &str,
        ctx: &'a crate::ScriptContext,
    ) -> Option<(&'a str, String)> {
        let name = script_ref.strip_prefix('{')?.strip_suffix('}')?;
        ctx.values
            .get(name)
            .map(|content| (content.as_str(), name.to_string()))
    }

    fn apply_request_test_result(
        request: &mut crate::RequestData,
        result: &crate::ScriptExecutionResult,
    ) {
        if !result.success {
            return;
        }
        if let Some(mods) = &result.request_modifications {
            if let Some(method) = &mods.method {
                request.method = method.clone();
            }
            if let Some(headers) = &mods.headers {
                request.headers = headers.clone();
            }
            if mods.body.is_some() {
                request.body = mods.body.clone();
            }
        }
    }

    fn apply_response_test_result(
        response: &mut crate::ResponseData,
        result: &crate::ScriptExecutionResult,
    ) {
        if !result.success {
            return;
        }
        if let Some(mods) = &result.response_modifications {
            if let Some(status) = mods.status {
                response.status = status;
            }
            if let Some(status_text) = &mods.status_text {
                response.status_text = status_text.clone();
            }
            if let Some(headers) = &mods.headers {
                response.headers = headers.clone();
            }
            if mods.body.is_some() {
                response.body = mods.body.clone();
            }
        }
    }

    pub fn new(scripts_dir: PathBuf) -> Self {
        Self {
            engine: ScriptEngine::new(ScriptEngineConfig {
                scripts_dir,
                timeout_ms: 10000,
                max_memory: 32 * 1024 * 1024,
            }),
        }
    }

    pub async fn init(&self) -> Result<(), crate::ScriptError> {
        self.engine.init().await
    }

    pub fn engine(&self) -> &ScriptEngine {
        &self.engine
    }

    pub async fn execute_request_scripts(
        &self,
        script_names: &[String],
        request: &mut crate::RequestData,
        ctx: &crate::ScriptContext,
    ) -> Vec<crate::ScriptExecutionResult> {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let mut result = if let Some((content, name)) = Self::inline_script(script_name, ctx) {
                let mut result = self
                    .engine
                    .execute_inline_rule(
                        ScriptType::Request,
                        content,
                        Some(request),
                        None,
                        ctx,
                        None,
                    )
                    .await;
                result.script_name = format!("{{{name}}}");
                Self::apply_request_test_result(request, &result);
                result
            } else {
                self.engine
                    .execute_request_script(script_name, request, ctx)
                    .await
            };
            result.script_type = ScriptType::Request;
            results.push(result);
        }
        results
    }

    pub async fn execute_request_scripts_with_config(
        &self,
        script_names: &[String],
        request: &mut crate::RequestData,
        ctx: &crate::ScriptContext,
        cfg: &UnifiedConfig,
    ) -> Vec<crate::ScriptExecutionResult> {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let mut result = if let Some((content, name)) = Self::inline_script(script_name, ctx) {
                let mut result = self
                    .engine
                    .execute_inline_rule(
                        ScriptType::Request,
                        content,
                        Some(request),
                        None,
                        ctx,
                        Some(cfg),
                    )
                    .await;
                result.script_name = format!("{{{name}}}");
                Self::apply_request_test_result(request, &result);
                result
            } else {
                self.engine
                    .execute_request_script_with_config(script_name, request, ctx, cfg)
                    .await
            };
            result.script_type = ScriptType::Request;
            results.push(result);
        }
        results
    }

    pub async fn execute_response_scripts(
        &self,
        script_names: &[String],
        response: &mut crate::ResponseData,
        ctx: &crate::ScriptContext,
    ) -> Vec<crate::ScriptExecutionResult> {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let mut result = if let Some((content, name)) = Self::inline_script(script_name, ctx) {
                let mut result = self
                    .engine
                    .execute_inline_rule(
                        ScriptType::Response,
                        content,
                        None,
                        Some(response),
                        ctx,
                        None,
                    )
                    .await;
                result.script_name = format!("{{{name}}}");
                Self::apply_response_test_result(response, &result);
                result
            } else {
                self.engine
                    .execute_response_script(script_name, response, ctx)
                    .await
            };
            result.script_type = ScriptType::Response;
            results.push(result);
        }
        results
    }

    pub async fn execute_response_scripts_with_config(
        &self,
        script_names: &[String],
        response: &mut crate::ResponseData,
        ctx: &crate::ScriptContext,
        cfg: &UnifiedConfig,
    ) -> Vec<crate::ScriptExecutionResult> {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let mut result = if let Some((content, name)) = Self::inline_script(script_name, ctx) {
                let mut result = self
                    .engine
                    .execute_inline_rule(
                        ScriptType::Response,
                        content,
                        None,
                        Some(response),
                        ctx,
                        Some(cfg),
                    )
                    .await;
                result.script_name = format!("{{{name}}}");
                Self::apply_response_test_result(response, &result);
                result
            } else {
                self.engine
                    .execute_response_script_with_config(script_name, response, ctx, cfg)
                    .await
            };
            result.script_type = ScriptType::Response;
            results.push(result);
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_decode_scripts(
        &self,
        script_names: &[String],
        phase: &str,
        request: &crate::RequestData,
        request_body_bytes: &[u8],
        response: &crate::ResponseData,
        response_body_bytes: &[u8],
        ctx: &crate::ScriptContext,
    ) -> Vec<
        std::result::Result<(crate::DecodeOutput, Vec<crate::ScriptLogEntry>), crate::ScriptError>,
    > {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let result = self
                .engine
                .execute_decode_script(
                    script_name,
                    phase,
                    request,
                    request_body_bytes,
                    response,
                    response_body_bytes,
                    ctx,
                )
                .await;
            results.push(result);
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_decode_scripts_with_config(
        &self,
        script_names: &[String],
        phase: &str,
        request: &crate::RequestData,
        request_body_bytes: &[u8],
        response: &crate::ResponseData,
        response_body_bytes: &[u8],
        ctx: &crate::ScriptContext,
        cfg: &UnifiedConfig,
    ) -> Vec<
        std::result::Result<(crate::DecodeOutput, Vec<crate::ScriptLogEntry>), crate::ScriptError>,
    > {
        if !bifrost_core::scripts_allowed() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for script_name in script_names {
            let result = self
                .engine
                .execute_decode_script_with_config(
                    script_name,
                    phase,
                    request,
                    request_body_bytes,
                    response,
                    response_body_bytes,
                    ctx,
                    cfg,
                )
                .await;
            results.push(result);
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_parser_script_with_config(
        &self,
        script_ref: &str,
        phase: &str,
        request: &crate::RequestData,
        request_body_bytes: &[u8],
        response: &crate::ResponseData,
        response_body_bytes: &[u8],
        ctx: &crate::ScriptContext,
        cfg: &UnifiedConfig,
    ) -> std::result::Result<(crate::DecodeOutput, Vec<crate::ScriptLogEntry>), crate::ScriptError>
    {
        if !bifrost_core::scripts_allowed() {
            return Ok((
                crate::DecodeOutput {
                    data: String::new(),
                    code: "resource_pressure".into(),
                    msg: "parser script paused by resource pressure".into(),
                },
                Vec::new(),
            ));
        }
        self.engine
            .execute_parser_script_with_config(
                script_ref,
                phase,
                request,
                request_body_bytes,
                response,
                response_body_bytes,
                ctx,
                cfg,
            )
            .await
    }
}
