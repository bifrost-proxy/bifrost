use crate::im_gateway::types::TaskRunStatus;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::fmt::Write;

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

/// Only scheduled Markdown enters this conversion. The Weixin transport owns
/// paragraph spacing and retries, and must not reinterpret arbitrary plain text.
pub(super) fn weixin_text(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut lists = Vec::new();
    let mut links = Vec::new();
    for event in Parser::new(markdown) {
        match event {
            Event::Start(Tag::Heading { .. }) => out.push('【'),
            Event::End(TagEnd::Heading(_)) => out.push_str("】\n"),
            Event::Start(Tag::List(first)) => lists.push(first),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                if let Some(Some(number)) = lists.last_mut() {
                    let _ = write!(out, "{number}. ");
                    *number += 1;
                } else {
                    out.push_str("• ");
                }
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                links.push((out.len(), dest_url));
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some((start, url)) = links.pop() {
                    let label = &out[start..];
                    if label != url.as_ref()
                        && (url.starts_with("https://") || url.starts_with("http://"))
                    {
                        if !label.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(&url);
                    }
                }
            }
            Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
                out.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::Rule => out.push_str("——\n"),
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::CodeBlock) => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            _ => {}
        }
    }
    if out.trim().is_empty() {
        return markdown.trim().to_owned();
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_keeps_markdown_for_post_and_readable_sources_for_weixin() {
        let md =
            "# 早报\n\n### 国内\n\n**① 要闻**\n正文。[来源](https://example.org/a_(b))\n\n- 下一条";
        let body = agent_body(
            "简报",
            TaskRunStatus::Success,
            Some(md),
            Some("debug"),
            4096,
        );
        assert_eq!(body, md);
        assert_eq!(
            weixin_text(&body),
            "【早报】\n【国内】\n① 要闻\n正文。来源 https://example.org/a_(b)\n• 下一条"
        );
    }

    #[test]
    fn preserve_code_and_do_not_duplicate_autolinks() {
        let md = "1. <https://example.org>\n2. `a_b`\n\n```rust\n**literal**\n```";
        assert_eq!(
            weixin_text(md),
            "1. https://example.org\n2. a_b\n**literal**"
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
    fn fallback_and_failure_do_not_leak_execution_transcript() {
        assert_eq!(
            agent_body("简报", TaskRunStatus::Success, Some(" "), Some("正文"), 100),
            "正文"
        );
        assert!(agent_body("简报", TaskRunStatus::Success, None, None, 100).contains("未返回正文"));
        let error = agent_body(
            "简报",
            TaskRunStatus::Failed,
            Some("internal"),
            Some("trace"),
            100,
        );
        assert_eq!(error, "定时任务「简报」执行失败，请查看运行记录。");
    }
}
