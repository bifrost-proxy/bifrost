//! Versioned data-only views. Neither a sender nor a tool executor.
use super::{weixin::table::render_report, ImChannelCapabilities, ImSendSupportLevel};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewSpec {
    version: u8,
    view: View,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum View {
    Report {
        summary: Summary,
        components: Vec<Component>,
    },
    Review {
        #[serde(rename = "ref")]
        reference: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Summary {
    pub title: String,
    pub body: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Metric {
    pub label: String,
    pub value: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Chart {
    pub title: String,
    pub labels: Vec<String>,
    pub values: Vec<i32>,
}

impl Chart {
    // Reserve four full-width characters per line. Keep original labels in
    // text, card and tooltip, even when a narrow axis has to skip ticks.
    pub(super) fn ticks(&self) -> Vec<String> {
        let n = self.labels.len();
        self.labels
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if n > 6 && ![0, n / 2, n - 1].contains(&i) {
                    return String::new();
                }
                let chars: Vec<_> = s.chars().collect();
                if chars.len() <= 5 {
                    return s.clone();
                }
                let mut tick: String = chars[..4].iter().collect();
                tick.push('\n');
                tick.extend(chars[4..].iter().take(if chars.len() > 8 { 3 } else { 4 }));
                if chars.len() > 8 {
                    tick.push('…');
                }
                tick
            })
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grid {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(super) enum Component {
    Metrics { items: Vec<Metric> },
    Chart(Chart),
    Table(Grid),
}

#[derive(Serialize)]
pub(super) struct Report {
    pub summary: Summary,
    pub components: Vec<Component>,
    pub choices: Vec<Choice>,
}

#[derive(Serialize)]
pub(super) struct Choice {
    pub action: &'static str,
    pub label: &'static str,
}

fn valid(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= max
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !text.contains("://")
        && !text.to_ascii_lowercase().contains("javascript:")
        && !text.contains(['<', '>'])
}

impl ViewSpec {
    fn resolve(self) -> Result<Report, &'static str> {
        if self.version != 1 {
            return Err("Expected ViewSpec version 1");
        }
        match self.view {
            View::Review { reference } => {
                if reference != "A12" {
                    return Err("Unknown demo review");
                }
                Ok(Report {
                    summary: Summary {
                        title: "兑换积木 · A12".into(),
                        body: "小满申请兑换一套积木。家长同意后仍需本人确认。演示不会扣分。".into(),
                    },
                    components: vec![Component::Metrics {
                        items: [("当前积分", "5"), ("需用积分", "2"), ("预计剩余", "3")]
                            .map(|(label, value)| Metric {
                                label: label.into(),
                                value: value.into(),
                            })
                            .into(),
                    }],
                    choices: vec![
                        Choice {
                            action: "A12.approve",
                            label: "同意 A12",
                        },
                        Choice {
                            action: "A12.reject",
                            label: "拒绝 A12",
                        },
                    ],
                })
            }
            View::Report {
                summary,
                components,
            } => {
                if !valid(&summary.title, 40) || !valid(&summary.body, 240) {
                    return Err("Invalid summary (title 1–40, body 1–240 plain characters)");
                }
                if components.len() > 3 {
                    return Err("At most three components");
                }
                for (i, part) in components.iter().enumerate() {
                    if components[..i]
                        .iter()
                        .any(|p| std::mem::discriminant(p) == std::mem::discriminant(part))
                    {
                        return Err("Duplicate component");
                    }
                    match part {
                        Component::Metrics { items: metrics } => {
                            if metrics.is_empty()
                                || metrics.len() > 3
                                || metrics
                                    .iter()
                                    .any(|m| !valid(&m.label, 12) || !valid(&m.value, 12))
                            {
                                return Err("Expected at most 3 metrics of up to 12 characters");
                            }
                        }
                        Component::Chart(c) => {
                            if !valid(&c.title, 24)
                                || !(2..=12).contains(&c.values.len())
                                || c.labels.len() != c.values.len()
                                || c.labels.iter().any(|s| !valid(s, 32))
                                || c.values.iter().any(|v| v.unsigned_abs() > 999_999)
                            {
                                return Err(
                                    "Expected 2–12 labeled trend values between -999999 and 999999",
                                );
                            }
                        }
                        Component::Table(t) => {
                            if !(1..=6).contains(&t.columns.len())
                                || t.columns.iter().any(|s| !valid(s, 24))
                                || t.rows.len() > 120
                                || t.rows.iter().any(|r| {
                                    r.len() != t.columns.len()
                                        || r.iter().any(|s| !s.is_empty() && !valid(s, 256))
                                })
                            {
                                return Err("Invalid table size or row shape");
                            }
                        }
                    }
                }
                Ok(Report {
                    summary,
                    components,
                    choices: vec![],
                })
            }
        }
    }
}

impl Report {
    fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.summary.body.clone()];
        for part in &self.components {
            match part {
                Component::Metrics { items } => {
                    lines.push(
                        items
                            .iter()
                            .map(|m| format!("{} {}", m.label, m.value))
                            .collect::<Vec<_>>()
                            .join("   ·   "),
                    );
                }
                Component::Chart(c) => {
                    lines.push(format!(
                        "{}\n{}",
                        c.title,
                        c.labels
                            .iter()
                            .zip(&c.values)
                            .map(|(l, v)| format!("{l} {v}"))
                            .collect::<Vec<_>>()
                            .join("  /  ")
                    ));
                }
                Component::Table(t) => {
                    let mut rows = vec![t.columns.join("  |  ")];
                    rows.extend(t.rows.iter().map(|r| r.join("  |  ")));
                    if t.rows.is_empty() {
                        rows.push("暂无记录".into());
                    }
                    lines.push(rows.join("\n"));
                }
            }
        }
        if !self.choices.is_empty() {
            lines.push(format!(
                "模拟回复「{}」或「{}」",
                self.choices[0].label, self.choices[1].label
            ));
        }
        lines
    }
}

fn native_limit(caps: &ImChannelCapabilities, kind: &str, limit: u64) -> Option<usize> {
    let part = caps.send.part(kind)?;
    (part.support == ImSendSupportLevel::Native)
        .then(|| part.max_bytes.unwrap_or(limit).min(limit) as usize)
}

fn card(report: &Report, lines: &[String], limit: usize) -> Option<Value> {
    let mut elements = vec![];
    for line in lines {
        elements.push(json!({"tag":"div","text":{"tag":"plain_text","content":line}}));
    }
    for choice in &report.choices {
        elements.push(json!({"tag":"button","disabled":true,"text":{"tag":"plain_text","content":choice.label}}));
    }
    let card = json!({
        "schema":"2.0",
        "header":{"template":"turquoise","title":{"tag":"plain_text","content":format!("演示 · {}", report.summary.title)}},
        "body":{"elements":elements}
    });
    (serde_json::to_vec(&card).ok()?.len() <= limit).then_some(card)
}

pub(crate) fn preview(
    spec: ViewSpec,
    feishu: &ImChannelCapabilities,
    weixin: &ImChannelCapabilities,
    pages: usize,
) -> Result<Value, &'static str> {
    let report = spec.resolve()?;
    let lines = report.lines();
    let text = format!("演示 · {}\n{}", report.summary.title, lines.join("\n\n"));
    let feishu = native_limit(feishu, "native_card", 24 * 1024)
        .and_then(|limit| card(&report, &lines, limit));
    let images = native_limit(weixin, "image", 10 * 1024 * 1024)
        .filter(|_| pages > 0)
        .and_then(|limit| render_report(&report, pages.min(3), limit))
        .unwrap_or_default()
        .into_iter()
        .map(|png| STANDARD.encode(png))
        .collect::<Vec<_>>();
    let ticks = report.components.iter().find_map(|p| match p {
        Component::Chart(c) => Some(c.ticks()),
        _ => None,
    });
    Ok(json!({"ticks":ticks,"web":report,"text":text,"feishu":feishu,"images":images}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::{ImProviderType, ImSendCapabilities, ImSendPartCapability};

    fn spec(parts: Value) -> ViewSpec {
        serde_json::from_value(json!({"version":1,"view":{"type":"Report","summary":{"title":"Solar","body":"Watt hours"},"components":parts}})).unwrap()
    }

    #[test]
    fn view_preview_rejects_extra_fields_and_malformed_data() {
        for input in [
            json!({"type":"Review","ref":"A12","cost":1}),
            json!({"type":"Review","ref":"A12","action":"override"}),
            json!({"type":"Query"}),
            json!({"type":"Report","summary":{"title":"test","body":"hello"},"components":[{"type":"Mutation"}]}),
            json!({"type":"Report","summary":{"title":"test","body":"hello"},"components":[{"type":"Chart","title":"t","values":[1,2],"labels":["A","B"],"url":"x"}]}),
        ] {
            assert!(serde_json::from_value::<ViewSpec>(json!({"version":1,"view":input})).is_err());
        }
        let mut v = spec(json!([]));
        v.version = 2;
        assert!(v.resolve().is_err());
        for body in [
            "",
            "https://example.org",
            "<script>",
            "\u{202e}",
            "javascript:alert(1)",
            &"x".repeat(241),
        ] {
            let v:ViewSpec=serde_json::from_value(json!({"version":1,"view":{"type":"Report","summary":{"title":"ok","body":body},"components":[]}})).unwrap();
            assert!(v.resolve().is_err());
        }
        let empty = json!({"type":"Table","columns":["test"],"rows":[]});
        assert!(spec(json!([])).resolve().is_ok());
        assert!(spec(json!([empty])).resolve().unwrap().lines()[1].contains("暂无记录"));
        for parts in [
            json!([empty, empty]),
            json!([empty, empty, empty, empty]),
            json!([{"type":"Metrics","items":[]}]),
            json!([{"type":"Metrics","items":[{"label":"","value":"a"}]}]),
            json!([{"type":"Chart","title":"W","labels":["a"],"values":[1,2]}]),
            json!([{"type":"Chart","title":"W","labels":["a","b"],"values":[1,i32::MIN]}]),
            json!([{"type":"Table","columns":["a"],"rows":[["a","b"]]}]),
            json!([{"type":"Table","columns":["a"],"rows":vec![vec![""];121]}]),
        ] {
            assert!(spec(parts).resolve().is_err());
        }
    }

    fn caps(limit: u64) -> ImChannelCapabilities {
        ImChannelCapabilities {
            send: ImSendCapabilities {
                provider_id: "offline".into(),
                provider_type: ImProviderType::Webhook,
                destinations: vec![],
                receive_id_types: vec![],
                requires_context: false,
                parts: ["native_card", "image"]
                    .into_iter()
                    .map(|kind| {
                        (
                            kind.into(),
                            ImSendPartCapability {
                                support: ImSendSupportLevel::Native,
                                delivered_as: None,
                                max_bytes: Some(limit),
                                reason: None,
                            },
                        )
                    })
                    .collect(),
            },
            interaction: Default::default(),
            conversation: Default::default(),
        }
    }

    #[test]
    fn view_preview_raster_paginates_signed_trends_and_falls_back_atomically() {
        let parts = json!([
            {"type":"Metrics","items":[{"label":"Net","value":"42"}]},
            {"type":"Table","columns":["Hour","Watts"],"rows":vec![vec!["01","42"];40]},
            {"type":"Chart","title":"Energy","labels":["morning","noon","evening"],"values":[-999999,0,999999]},
        ]);
        let full = caps(10 * 1024 * 1024);
        let result = preview(spec(parts.clone()), &full, &full, 3).unwrap();
        let pages = result["images"].as_array().unwrap();
        assert_eq!(pages.len(), 2);
        for page in pages {
            let bytes = STANDARD.decode(page.as_str().unwrap()).unwrap();
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
            let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
            assert_eq!(width, 2184);
            assert!(width * height <= 16 * 1024 * 1024);
        }
        let fallback = preview(spec(parts), &full, &full, 1).unwrap();
        assert_eq!(fallback["images"], json!([]));
        assert_eq!(fallback["text"], result["text"]);
        let chart = json!([{"type":"Chart","title":"Trend","labels":["AB","CD"],"values":[0,0]}]);
        let tiny = caps(1);
        let limited = preview(spec(chart), &tiny, &tiny, 3).unwrap();
        assert!(limited["feishu"].is_null());
        assert_eq!(limited["images"], json!([]));
        let unsupported =
            json!([{"type":"Metrics","items":[{"label":"missing","value":"\u{10ffff}"}]}]);
        assert_eq!(
            preview(spec(unsupported), &full, &full, 1).unwrap()["images"],
            json!([])
        );
        let labels = Chart {
            title: "demo".into(),
            labels: vec!["这是很长的横坐标标签".into(); 12],
            values: vec![0; 12],
        }
        .ticks();
        assert_eq!(labels[0], "这是很长\n的横坐…");
        assert_eq!(labels.iter().filter(|t| !t.is_empty()).count(), 3);
    }
}
