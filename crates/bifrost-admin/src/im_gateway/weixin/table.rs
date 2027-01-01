//! A table is an optional presentation of a queued text part. The durable
//! queue only needs Markdown and stable IDs, never media keys or PNG bytes.
mod raster;
use super::*;
use crate::im_gateway::delivery::{Budget, Window};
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

fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let mut chars = line.strip_prefix('|').unwrap_or(line).chars().peekable();
    let mut result = Vec::new();
    let mut cell = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('|' | '\\')) => cell.push(chars.next().unwrap()),
            '|' => {
                result.push(cell.trim().to_owned());
                cell.clear();
                if chars.peek().is_none() {
                    return result;
                }
            }
            _ => cell.push(c),
        }
    }
    result.push(cell.trim().to_owned());
    result
}

impl Table {
    fn wide(markdown: &str) -> Option<Self> {
        let mut lines = markdown.lines();
        let header = cells(lines.next()?);
        let separators = cells(lines.next()?);
        let count = header.len();
        if count > 10 || count != separators.len() || lines.clone().count() > 60 {
            return None;
        }
        let mut rows = vec![header];
        for line in lines {
            let mut row = cells(line);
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
    pub async fn prepare(id: &str, text: &str, spans: Vec<Range<usize>>) -> Self {
        if spans.is_empty() || spans.len() > 8 || text.len() > 32 * 1024 {
            return Self::default();
        }
        let tables: Vec<_> = spans
            .into_iter()
            .filter_map(|range| Table::wide(&text[range.clone()]).map(|table| (range, table)))
            .collect();
        if tables.is_empty() || tables.len() > 3 {
            return Self::default();
        }
        // Avoid tying up an IM worker or allocating many canvases concurrently.
        static RENDER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let Ok(Ok(slot)) = tokio::time::timeout(Duration::from_secs(2), RENDER.acquire()).await
        else {
            return Self::default();
        };
        let text = text.to_owned();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let mut plan = Self::default();
            let mut start = 0;
            let mut total = 0;
            for (range, table) in tables {
                let Some(png) = raster::render(&table) else {
                    continue;
                };
                total += png.len();
                if total > MAX_OUTBOUND_IMAGE_BYTES {
                    return Self::default();
                }
                plan.push(&id, &text[start..range.start], None);
                plan.push(&id, &text[range.clone()], Some(png));
                start = range.end;
            }
            plan.push(&id, &text[start..], None);
            plan
        })
        .await
        .unwrap_or_default()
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

    // Keep the regular final reserve, plus one text fallback per image.
    pub fn fits(&self, window: &Window, mut budget: Budget, now: u64) -> bool {
        if self.images.is_empty() {
            return false;
        }
        budget.limit = budget
            .limit
            .saturating_sub((self.parts.len() + self.images.len() - 1) as u32);
        window.reason(budget, now, Intent::Attachment).is_none()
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
        assert!(Table::wide(&format!("{}\n{}", "x|".repeat(12), "-|".repeat(12))).is_none());
    }
}
