//! Closed Card JSON 2.0 projection. No platform client or callback registration.
use super::{Chart, Component, Grid, Report};
use crate::im_gateway::{
    feishu::feishu_card_exceeds_limit, markdown_converter::convert_to_feishu_markdown,
};
use serde_json::{json, Value};

fn text(value: &str) -> Value {
    json!({"tag":"div","text":{"tag":"plain_text","content":value}})
}

fn columns(elements: impl Iterator<Item = Vec<Value>>) -> Value {
    let columns: Vec<_> = elements
        .map(|items| {
            json!({
                "tag":"column","width":"weighted","weight":1,
                "vertical_spacing":"small","elements":items
            })
        })
        .collect();
    json!({"tag":"column_set","flex_mode":"none","horizontal_spacing":"medium","columns":columns})
}

fn chart(c: &Chart) -> Value {
    let points: Vec<_> = c
        .labels
        .iter()
        .zip(&c.values)
        .map(|(label, value)| json!({"period":label,"amount":value}))
        .collect();
    let mut spec = json!({
        "type":"line","title":{"text":c.title},
        "data":{"values":points},"xField":"period","yField":"amount",
        "label":{"visible":c.values.len()<=6},
        "axes":[{"orient":"bottom","type":"band"},{"orient":"left","type":"linear","zero":true}]
    });
    if c.values.iter().any(|n| *n < 0) {
        spec["markLine"] =
            json!({"y":0,"label":{"visible":true,"text":"0"},"endSymbol":{"visible":false}});
    }
    json!({"tag":"chart","aspect_ratio":"4:3","color_theme":"brand","chart_spec":spec})
}

// Preserve signed numbers, Unicode minus, units and leading zeros as text.
fn table(grid: &Grid, count: usize) -> Value {
    let columns: Vec<_> = grid
        .columns
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let numeric = grid.rows.iter().all(|row| {
                row[i]
                    .replace('−', "-")
                    .parse::<f64>()
                    .is_ok_and(f64::is_finite)
            });
            json!({"name":format!("c{i}"),"display_name":title,"data_type":"text",
            "width":"auto","horizontal_align":if numeric{"right"}else{"left"}})
        })
        .collect();
    let rows: Vec<Value> = grid
        .rows
        .iter()
        .take(count)
        .map(|row| {
            Value::Object(
                row.iter()
                    .enumerate()
                    .map(|(i, v)| (format!("c{i}"), json!(v)))
                    .collect(),
            )
        })
        .collect();
    json!({"tag":"table","page_size":5,"row_height":"low","freeze_first_column":true,
        "header_style":{"bold":true,"background_style":"grey"},"columns":columns,"rows":rows})
}

fn fits(card: &Value, limit: usize) -> bool {
    !feishu_card_exceeds_limit(card) && card.to_string().len() <= limit
}

pub(super) fn build(
    report: &Report,
    lines: &[String],
    limit: usize,
    demo: bool,
) -> (Option<Value>, Vec<String>) {
    let mut warnings = vec![];
    let mut body = vec![text(&report.summary.body)];
    let mut table_slot = None;
    for (part, line) in report.components.iter().zip(&lines[1..]) {
        let element = match part {
            Component::Metrics {items} => columns(items.iter().map(|metric|{
                let label=json!({"tag":"div","text":{
                    "tag":"plain_text","text_color":"grey","content":metric.label
                }});
                let value=json!({"tag":"div","text":{
                    "tag":"plain_text","text_size":"heading-2","text_color":"blue","content":metric.value
                }});
                vec![label,value]
            })),
            Component::Chart(c) if c.labels.iter().enumerate().any(|(i,l)|c.labels[..i].contains(l))=>{
                warnings.push("横轴标签重复，趋势改用文字，保留所有点位。".to_owned());
                text(line)
            }
            Component::Chart(c)=>chart(c),
            Component::Table(grid) if grid.rows.is_empty()=>text(line),
            Component::Table(grid)=>{
                table_slot=Some((body.len(),grid));
                table(grid,grid.rows.len())
            }
        };
        body.push(element);
    }
    if !report.choices.is_empty() {
        // Only this host-owned literal enters the shared IM Markdown converter.
        body.push(json!({"tag":"markdown","element_id":"review_state",
            "content":convert_to_feishu_markdown("**审批状态** · 等待家长处理（演示）")}));
        body.push(columns(report.choices.iter().enumerate().map(|(i, c)| {
            vec![
                json!({"tag":"button","type":if i==0{"primary"}else{"default"},
                "width":"fill","text":{"tag":"plain_text","content":c.label},
                "disabled":true,"disabled_tips":{"tag":"plain_text","content":"仅在本地演示区操作"},
                "behaviors":[{"type":"callback","value":{"preview_only":true}}]}),
            ]
        })));
    }
    let title = if demo {
        format!("演示 · {}", report.summary.title)
    } else {
        report.summary.title.clone()
    };
    let assemble = |elements: &[Value]| {
        json!({
            "schema":"2.0","config":{"update_multi":true},
            "header":{"template":"blue","title":{"tag":"plain_text","content":title}},
            "body":{"elements":elements}
        })
    };
    let card = assemble(&body);
    if fits(&card, limit) {
        return (Some(card), warnings);
    }
    let Some((i, grid)) = table_slot else {
        return (None, warnings);
    };
    // Keep the remaining components in place. Bound attempts to 10, 5, 2, 1 rows.
    let mut count = grid.rows.len().saturating_sub(1).min(10);
    while count > 0 {
        body[i] = table(grid, count);
        let note = format!(
            "卡片大小受限，表格仅展示前 {count} 行，共 {} 行。完整数据见 CLI。",
            grid.rows.len()
        );
        body.insert(i + 1, text(&note));
        let shortened = assemble(&body);
        if fits(&shortened, limit) {
            warnings.push(note);
            return (Some(shortened), warnings);
        }
        body.remove(i + 1);
        count /= 2;
    }
    let note = "卡片大小受限，完整表格见 CLI。";
    body[i] = text(note);
    warnings.push(note.to_owned());
    let shortened = assemble(&body);
    (fits(&shortened, limit).then_some(shortened), warnings)
}
