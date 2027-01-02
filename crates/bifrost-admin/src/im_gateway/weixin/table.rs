//! A table is an optional presentation of a queued text part. The durable
//! queue only needs Markdown and stable IDs, never media keys or PNG bytes.
mod layout;
mod raster;
mod report;
use super::*;
use crate::im_gateway::delivery::{Budget, Window};
pub(in crate::im_gateway) use report::render_report;
pub(in crate::im_gateway) use report::tree::render_tree;
use std::collections::VecDeque;
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy)]
enum Alignment {
    Left,
    Right,
    Center,
}

struct Table {
    rows: Vec<Vec<String>>,
    align: Vec<Alignment>,
}

// Bound the actual work, including sparse rows which expand during padding.
const MAX_SOURCE: usize = 1024 * 1024;
const MAX_PLAN_BYTES: usize = 24 * 1024 * 1024;
const MAX_CELLS: usize = 64 * 1024;

fn raw_cells(line: &str) -> impl Iterator<Item = &str> {
    let line = line.trim();
    let mut escaped = false;
    line.strip_prefix('|')
        .unwrap_or(line)
        .split_terminator(move |c| {
            let separator = c == '|' && !escaped;
            escaped = c == '\\' && !escaped;
            separator
        })
}

fn cells(line: &str, count: usize) -> Vec<String> {
    raw_cells(line)
        .take(count + 1)
        .map(|raw| {
            let mut chars = raw.trim().chars().peekable();
            let mut cell = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' if matches!(chars.peek(), Some('|' | '\\')) => {
                        cell.push(chars.next().unwrap())
                    }
                    _ => cell.push(c),
                }
            }
            cell
        })
        .collect()
}

impl layout::Page {
    // Preserve the original Markdown (including escapes and emphasis). A
    // rejected/replayed page only owns its rows and its slice of the columns.
    fn markdown(&self, source: &str, count: usize) -> String {
        let mut lines = source.lines();
        let heading = lines.by_ref().take(2).collect::<Vec<_>>();
        let body = lines.skip(self.first - 1).take(self.rows.len());
        heading
            .into_iter()
            .chain(body)
            .map(|line| {
                if self.columns.len() == count {
                    return line.to_owned();
                }
                let cells = raw_cells(line).collect::<Vec<_>>();
                let mut out = String::from("|");
                for col in &self.columns {
                    out.push_str(cells.get(col.index).copied().unwrap_or(""));
                    out.push('|');
                }
                out
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Table {
    fn wide(markdown: &str) -> Option<Self> {
        let mut lines = markdown.lines();
        let first = lines.next()?;
        let count = raw_cells(first).count();
        if count == 0 || count.checked_mul(lines.clone().count())? > MAX_CELLS {
            return None;
        }
        let header = cells(first, count);
        let separators = cells(lines.next()?, count);
        if count != separators.len() {
            return None;
        }
        let mut rows = vec![header];
        for line in lines {
            let mut row = cells(line, count);
            if row.len() > count {
                return None;
            }
            row.resize(count, String::new());
            rows.push(row);
        }
        let mut widths = vec![0; count];
        for cell in &mut rows {
            for (text, width) in cell.iter_mut().zip(&mut widths) {
                if let Some(label) = text.strip_prefix("**").and_then(|t| t.strip_suffix("**")) {
                    *text = label.to_owned();
                }
                *width = (*width).max(text.width());
            }
        }
        // A phone bubble fits roughly 48 narrow glyphs, including gutters.
        // Unicode display width counts a Chinese character as two, not its byte length.
        if count < 5
            && widths.iter().sum::<usize>() + count * 2 <= 48
            && widths.iter().all(|w| *w <= 26)
        {
            return None;
        }
        let align = separators
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let numeric = rows
                    .iter()
                    .skip(1)
                    .map(|r| &r[i])
                    .filter(|s| !s.is_empty())
                    .all(|v| {
                        v.chars().any(|c| c.is_ascii_digit())
                            && v.chars()
                                .all(|c| c.is_ascii_digit() || "+-,.¥￥$% ".contains(c))
                    });
                match (s.starts_with(':'), s.ends_with(':')) {
                    (true, true) => Alignment::Center,
                    (false, true) => Alignment::Right,
                    (false, false) if numeric => Alignment::Right,
                    _ => Alignment::Left,
                }
            })
            .collect();
        Some(Self { rows, align })
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub parts: VecDeque<(String, String)>,
    pub images: HashMap<String, Vec<u8>>,
}

impl Plan {
    pub async fn prepare(id: &str, text: &str, spans: Vec<Range<usize>>, attempts: usize) -> Self {
        if spans.is_empty()
            || attempts < 2
            || spans.iter().map(Range::len).sum::<usize>() > MAX_SOURCE
        {
            return Self::default();
        }
        // Bound parsing and layout too, including when the caller is cancelled.
        static RENDER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let Ok(Ok(slot)) = tokio::time::timeout(Duration::from_secs(2), RENDER.acquire()).await
        else {
            return Self::default();
        };
        let text = text.to_owned();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            Self::build(&id, &text, spans, attempts)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    }

    fn build(id: &str, text: &str, spans: Vec<Range<usize>>, mut attempts: usize) -> Option<Self> {
        let mut plan = Self::default();
        let mut start = 0;
        let mut available = MAX_PLAN_BYTES;
        for range in spans {
            let source = &text[range.clone()];
            let Some(table) = Table::wide(source) else {
                continue;
            };
            let prefix = text[start..range.start].trim_matches('\n');
            attempts = attempts.checked_sub(usize::from(!prefix.is_empty()))?;
            // Each image needs a separate wire ID and one possible text retry.
            let pages = layout::paginate(&table, attempts / 2)?;
            attempts -= pages.len() * 2;
            plan.push(id, prefix, None);
            for (index, page) in pages.iter().enumerate() {
                let png = raster::render(page, index + 1, pages.len())?;
                if png.len() > MAX_OUTBOUND_IMAGE_BYTES {
                    return None;
                }
                available = available.checked_sub(png.len())?;
                let body = page.markdown(source, table.align.len());
                plan.push(id, &body, Some(png));
            }
            start = range.end;
        }
        if plan.images.is_empty() || (attempts == 0 && !text[start..].trim_matches('\n').is_empty())
        {
            return None;
        }
        plan.push(id, &text[start..], None);
        Some(plan)
    }

    fn push(&mut self, id: &str, body: &str, png: Option<Vec<u8>>) {
        let body = body.trim_matches('\n');
        if body.is_empty() {
            return;
        }
        let wire_id = format!("{id}-table-{}", self.parts.len() + 1);
        if let Some(bytes) = png {
            self.images.insert(wire_id.clone(), bytes);
        }
        self.parts.push_back((wire_id, body.to_owned()));
    }

    // Recheck under the delivery lock after rendering. Another task may
    // have reserved a tool finish or sent a message in the meantime.
    pub fn available(window: &Window, budget: Budget, now: u64) -> usize {
        if window.reason(budget, now, Intent::Attachment).is_some() {
            return 0;
        }
        let paired = window.tools.values().filter(|tool| tool.live(now)).count();
        (budget.limit - window.used - budget.final_reserve) as usize - paired
    }

    pub fn fits(&self, window: &Window, budget: Budget, now: u64) -> bool {
        !self.images.is_empty()
            && self.parts.len() + self.images.len() <= Self::available(window, budget, now)
    }
}

impl WeixinProvider {
    pub(super) async fn table_item(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        bytes: Vec<u8>,
    ) -> Option<serde_json::Value> {
        let pending = PendingOutboundMedia {
            binding: Self::binding(config, ""),
            kind: OutboundMediaKind::Image,
            bytes,
            file_name: "table.png".into(),
            mime_type: Some("image/png".into()),
            created_at_ms: now_ms(),
        };
        let upload = self.upload_media_bytes(config, target, pending);
        let media = tokio::time::timeout(Duration::from_secs(15), upload)
            .await
            .ok()?
            .ok()?;
        Some(Self::outbound_media_item(&media))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weixin_table_width_counts_display_columns_and_respects_explicit_alignment() {
        let short = "项目 | 数量 | 单价\n---|---|---\n苹果 | 12 | 3";
        assert!(Table::wide(short).is_none());
        let text = "分类 | 名称 | 价格\n:---:|:---|---\n新鲜水果每日配送服务 | **草莓\\|蓝莓组合装** | 1,200.00";
        let table = Table::wide(text).unwrap();
        assert_eq!(table.rows[1][1], "草莓|蓝莓组合装");
        assert!(matches!(
            table.align[..],
            [Alignment::Center, Alignment::Left, Alignment::Right]
        ));
        let long = "项目 | 备注\n---|---\n配送 | 这是超过手机短单元格宽度的说明文字";
        assert!(Table::wide(long).is_some());
        assert!(Table::wide("a|b|c|d|e\n-|-|-|-|-\na|b|c|d|e").is_some());
        assert!(Table::wide(&format!("{}\n{}", "x|".repeat(12), "-|".repeat(12))).is_some());
    }
}
