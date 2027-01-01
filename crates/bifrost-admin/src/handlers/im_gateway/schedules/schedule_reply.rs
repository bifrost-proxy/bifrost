use crate::im_gateway::types::TaskRunStatus;

/// Keep the runner transcript, timing and failure detail in the run store.
pub(super) fn agent_body(
    name: &str,
    status: TaskRunStatus,
    response: Option<&str>,
    preview: Option<&str>,
    limit: usize,
) -> String {
    let state = match status {
        TaskRunStatus::Success => {
            if let Some(body) = [response, preview]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|text| !text.is_empty())
            {
                return bifrost_core::text::truncate_chars_with_ellipsis(body, limit);
            }
            "已完成，未返回正文"
        }
        TaskRunStatus::Failed => "执行失败，请查看运行记录",
        TaskRunStatus::Timeout => "执行超时，请查看运行记录",
        TaskRunStatus::Cancelled => "已取消",
        TaskRunStatus::Rejected => "未能启动，请查看运行记录",
        TaskRunStatus::Running => "正在执行",
    };
    format!("定时任务「{name}」{state}。")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_digest_preserves_markdown_without_a_code_wrapper() {
        let paragraph = "这是一段需要在手机上自然换行的新闻正文。".repeat(80);
        let md = format!("# 早报\n\n### 国内\n\n**① 要闻**\n{paragraph} [来源](https://example.org/a_(b))\n\n- 下一条");
        let body = agent_body(
            "简报",
            TaskRunStatus::Success,
            Some(&md),
            Some("debug"),
            4096,
        );
        assert_eq!(body, md);
    }

    #[test]
    fn preserve_code_fences_authored_in_the_reply() {
        let md = "说明\n\n```text\n**literal**\n```\n\n正文继续";
        assert_eq!(
            agent_body("示例", TaskRunStatus::Success, Some(md), None, 4096),
            md
        );
    }

    #[test]
    fn unicode_headlines_do_not_get_a_false_truncation_marker() {
        assert_eq!(
            agent_body("新闻", TaskRunStatus::Success, Some("中文标题"), None, 4),
            "中文标题"
        );
        assert_eq!(
            agent_body(
                "新闻",
                TaskRunStatus::Success,
                Some("中文标题和正文"),
                None,
                4
            ),
            "中文标题..."
        );
    }

    #[test]
    fn empty_success_uses_preview_or_completion_notice() {
        assert_eq!(
            agent_body("简报", TaskRunStatus::Success, Some(" "), Some("正文"), 100),
            "正文"
        );
        assert!(agent_body("简报", TaskRunStatus::Success, None, None, 100).contains("未返回正文"));
    }

    #[test]
    fn non_success_notices_never_include_partial_output_or_trace() {
        for (status, expected) in [
            (TaskRunStatus::Failed, "执行失败，请查看运行记录"),
            (TaskRunStatus::Timeout, "执行超时，请查看运行记录"),
            (TaskRunStatus::Cancelled, "已取消"),
            (TaskRunStatus::Rejected, "未能启动，请查看运行记录"),
            (TaskRunStatus::Running, "正在执行"),
        ] {
            assert_eq!(
                agent_body("简报", status, Some("internal"), Some("trace"), 100),
                format!("定时任务「简报」{expected}。")
            );
        }
    }
}
