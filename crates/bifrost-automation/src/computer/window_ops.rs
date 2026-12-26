use super::*;

impl ComputerService {
    pub(super) fn exec_window_manage(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        let window_id = opt_u64(args, "window_id");
        let focus = opt_bool(args, "focus").unwrap_or(false);
        let (x, y) = (opt_f64(args, "x"), opt_f64(args, "y"));
        let (width, height) = (opt_f64(args, "width"), opt_f64(args, "height"));
        let action = opt_str(args, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        if let Some(ref act) = action {
            if !matches!(act.as_str(), "minimize" | "close" | "fullscreen") {
                return Err(invalid_arg(format!(
                    "invalid window_manage action '{act}' (expected 'minimize', 'close', or 'fullscreen')"
                )));
            }
        }
        if x.is_some() != y.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'x' and 'y' when moving a window",
            ));
        }
        if width.is_some() != height.is_some() {
            return Err(invalid_arg(
                "window_manage requires both 'width' and 'height' when resizing a window",
            ));
        }
        if let (Some(w), Some(h)) = (width, height) {
            if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
                return Err(invalid_arg(
                    "window_manage 'width' and 'height' must be positive finite numbers",
                ));
            }
        }
        if !focus && x.is_none() && width.is_none() && action.is_none() {
            return Err(invalid_arg(
                "window_manage requires at least one of 'focus', ('x','y'), ('width','height'), or 'action'",
            ));
        }
        let res = self.backend.manage_window_with_action(
            window_id,
            t.app,
            focus,
            x,
            y,
            width,
            height,
            action.as_deref(),
        )?;
        self.settle_after_control(args, cfg)?;
        Ok(res)
    }

    pub(super) fn exec_state(
        &self,
        args: &Value,
        cfg: &ComputerUseConfig,
        app: Option<&str>,
    ) -> Result<Value> {
        let pid = opt_u64(args, "pid").map(|v| v as u32);
        let opts = AxQueryOptions {
            max_depth: opt_u64(args, "max_depth")
                .map(|v| (v as usize).clamp(1, 32))
                .unwrap_or(16),
            max_nodes: opt_u64(args, "max_nodes")
                .map(|v| (v as usize).clamp(10, 3000))
                .unwrap_or(1200),
            auto_launch: opt_bool(args, "auto_launch").unwrap_or(app.is_some()),
        };
        let query = opt_str(args, "query")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let disable_diff = opt_bool(args, "disable_diff").unwrap_or(false);
        let full = self.backend.get_ax_tree(app, pid, opts)?;
        let (total, focused, truncated, truncated_reason, omitted_nodes) = (
            full.elements.len(),
            full.focused_element,
            full.truncated,
            full.truncated_reason.clone(),
            full.omitted_nodes,
        );

        let (returned, ax_text, is_diff) = {
            let mut guard = self.last_snapshot.write();
            let res = if let Some(q) = query {
                let filtered = full.filter_query(q);
                let text = filtered.render_full();
                (filtered, text, false)
            } else {
                let (text, diff) = if disable_diff {
                    (full.render_full(), false)
                } else {
                    full.render_diff(guard.as_ref())
                };
                (full.clone(), text, diff)
            };
            *guard = Some(full);
            res
        };
        let screenshot = if opt_bool(args, "include_screenshot").unwrap_or(false) {
            Some(self.capture_screenshot(args, cfg, false)?)
        } else {
            None
        };
        let emit_snapshot = opt_bool(args, "include_snapshot").unwrap_or(false);
        let mut payload = json!({
            "ax_text": ax_text,
            "is_diff": is_diff,
            "element_count": returned.elements.len(),
            "total_element_count": total,
            "focused_element": focused,
        });
        if let Some(shot) = screenshot {
            payload["screenshot"] = json!(shot);
        }
        if truncated {
            payload["truncated"] = json!(true);
            if let Some(reason) = truncated_reason {
                payload["truncated_reason"] = json!(reason);
            }
            if let Some(omitted) = omitted_nodes {
                payload["omitted_nodes"] = json!(omitted);
            }
            payload["hint"] = json!(
                "AX tree was truncated; pass --query, --max-depth, or --max-nodes to narrow scope."
            );
        }
        if emit_snapshot {
            payload["snapshot"] = json!(returned);
        }
        if opt_bool(args, "include_document_text").unwrap_or(false) {
            let max_chars = opt_u64(args, "document_max_chars")
                .map(|v| (v as usize).clamp(1, 100_000))
                .unwrap_or(16_000);
            let doc = self.backend.get_document_text(app, pid, max_chars)?;
            payload["document_text"] = json!(doc);
        }
        Ok(payload)
    }
}
