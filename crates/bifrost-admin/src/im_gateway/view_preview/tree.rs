//! A host-owned data tree. Only checked values cross the rendering boundary.
use super::*;
use crate::im_gateway::weixin::table::render_tree;

macro_rules! kinds {
 ($name:ident: $($kind:ident),+) => {
 #[derive(Clone,Copy,Debug,PartialEq,Eq,Deserialize,Serialize)]
 #[serde(rename_all="camelCase")]
 pub(in crate::im_gateway) enum $name {$($kind),+}
 #[cfg(test)]
 impl $name {
    pub(super) const VARIANTS: &'static [Self] = &[$(Self::$kind),+];
 }
 }
}
kinds!(Layout: Card, Stack, Row, List, Steps, Tabs, Accordion, Carousel, Section, Dialog, Gallery, Form);
kinds!(Style: Title, Heading, Body, Muted, Strong, Markdown, Code, Info, Warning, Success, Error, Tag, Metric, Strike);
kinds!(Kind: Line, Area, Bar, HorizontalBar, Radar, Pie, Radial, SingleStackedBar, Scatter);
kinds!(Variant: Standard, Stacked, Step, Donut, SemiDonut);
kinds!(Field: Input, TextArea, Select, Date, DateRange, Slider, Check, Radio, Switch, Chips, Options, Button, FollowUp);
kinds!(Asset: Dawn, Lake, Sunset);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::im_gateway) struct Tree {
    pub title: String,
    pub children: Vec<Node>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(in crate::im_gateway) enum Node {
    Group {
        layout: Layout,
        #[serde(default)]
        title: String,
        #[serde(default)]
        active: usize,
        children: Vec<Node>,
    },
    Text {
        style: Style,
        text: String,
    },
    Rule {},
    Picture {
        asset: Asset,
        alt: String,
    },
    Metrics {
        items: Vec<Metric>,
    },
    Table(Grid),
    Plot(Plot),
    Question(Question),
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::im_gateway) struct Plot {
    pub kind: Kind,
    pub title: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub series: Vec<Series>,
    #[serde(default)]
    pub variant: Option<Variant>,
    #[serde(default)]
    pub x_label: String,
    #[serde(default)]
    pub y_label: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::im_gateway) struct Series {
    pub name: String,
    #[serde(default)]
    pub values: Vec<Option<i32>>,
    #[serde(default)]
    pub points: Vec<[i32; 2]>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::im_gateway) struct Question {
    pub kind: Field,
    pub label: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(default)]
    pub current: Vec<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub min_length: usize,
    #[serde(default)]
    pub range: Option<[i32; 3]>,
}
type Check<T> = Result<T, &'static str>;
fn optional(v: &str, n: usize) -> bool {
    v.is_empty() || valid(v, n)
}
fn distinct(v: &[String]) -> bool {
    v.iter()
        .enumerate()
        .all(|(i, s)| valid(s, 48) && !v[..i].contains(s))
}
impl Question {
    fn prompt(&self) -> Check<String> {
        let Self {
            kind,
            label,
            options,
            disabled,
            current,
            required,
            multiple,
            min_length,
            range,
        } = self;
        let multiple = matches!(kind, Field::Check | Field::Switch)
            || (*multiple && matches!(kind, Field::Options | Field::Chips));
        let choice = matches!(
            kind,
            Field::Radio
                | Field::Select
                | Field::Button
                | Field::FollowUp
                | Field::Check
                | Field::Switch
                | Field::Options
                | Field::Chips
        );
        if !valid(label, 120)
            || options.len() > 16
            || !distinct(options)
            || choice == options.is_empty()
            || !distinct(disabled)
            || disabled.iter().any(|v| !options.contains(v))
            || current.len() > if multiple { 16 } else { 1 }
            || current
                .iter()
                .any(|v| !valid(v, 200) || choice && (!options.contains(v) || disabled.contains(v)))
            || *min_length > 200
            || choice && !distinct(current)
            || (matches!(kind, Field::Slider) != range.is_some())
        {
            return Err("Invalid field or choice");
        }
        let mut lines = vec![if label.ends_with(['？', '?', '。']) {
            label.clone()
        } else {
            format!("{label}。")
        }];
        if !current.is_empty() {
            lines.push(format!("当前为{}。", current.join("、")))
        }
        if *required {
            lines.push("这项需要回答。".into())
        }
        if *min_length > 0 {
            lines.push(format!("请至少写 {min_length} 个字。"))
        }
        let available = options
            .iter()
            .filter(|v| !disabled.contains(v))
            .cloned()
            .collect::<Vec<_>>();
        lines.push(if let Some([lo, hi, step]) = *range {
            if lo >= hi
                || step <= 0
                || lo < -999999
                || hi > 999999
                || (hi - lo) % step != 0
                || current.first().is_some_and(|s| {
                    s.parse::<i32>()
                        .map_or(true, |v| v < lo || v > hi || (v - lo) % step != 0)
                })
            {
                return Err("Invalid slider range");
            }
            format!("请回复 {lo} 到 {hi} 之间的数值，每次相差 {step}。")
        } else if choice {
            if available.is_empty() {
                "目前没有可选项。".into()
            } else if *kind == Field::FollowUp {
                format!("可以回复「{}」。", available.join("」或「"))
            } else if multiple {
                format!("可多选，回复{}。", available.join("、"))
            } else {
                format!("请直接回复{}。", available.join("或"))
            }
        } else {
            match kind {
                Field::Date => "请回复一个日期，例如明天。",
                Field::DateRange => "请回复开始和结束日期。",
                Field::TextArea => "可分行回复。",
                _ if label.ends_with(['？', '?']) => "",
                _ => "请回复这项内容。",
            }
            .into()
        });
        Ok(lines.join(" ").trim_end().to_owned())
    }
}
impl Plot {
    pub fn slices(&self) -> bool {
        matches!(self.kind, Kind::Pie | Kind::Radial | Kind::SingleStackedBar)
    }
    fn check(&self) -> Check<()> {
        let scatter = self.kind == Kind::Scatter;
        if !valid(&self.title, 64)
            || !optional(&self.x_label, 32)
            || !optional(&self.y_label, 32)
            || self.labels.len() > 12
            || self.labels.iter().any(|v| !valid(v, 32))
            || scatter != self.labels.is_empty()
            || self.series.is_empty()
            || self.series.len() > if self.slices() { 1 } else { 4 }
            || (self.kind == Kind::Radar && self.labels.len() < 3)
            || !match self.variant.unwrap_or(Variant::Standard) {
                Variant::Standard => true,
                Variant::Stacked => matches!(self.kind, Kind::Bar | Kind::HorizontalBar),
                Variant::Step => matches!(self.kind, Kind::Line | Kind::Area),
                Variant::Donut | Variant::SemiDonut => self.kind == Kind::Pie,
            }
        {
            return Err("Invalid chart shape");
        }
        for s in &self.series {
            if !valid(&s.name, 48)
                || s.values.len() != self.labels.len()
                || s.points.len() > 24
                || scatter == s.points.is_empty()
                || s.points
                    .iter()
                    .flatten()
                    .chain(s.values.iter().flatten())
                    .any(|v| v.unsigned_abs() > 999999)
                || !scatter && s.values.iter().all(Option::is_none)
                || (self.slices() || self.kind == Kind::Radar)
                    && s.values.iter().any(|v| v.is_none_or(|v| v < 0))
                || self.slices() && s.values.iter().flatten().all(|v| *v == 0)
            {
                return Err("Invalid series values");
            }
        }
        Ok(())
    }
    pub fn entries(&self) -> Vec<String> {
        self.series
            .iter()
            .map(|s| {
                let values = if self.kind == Kind::Scatter {
                    s.points
                        .iter()
                        .map(|[x, y]| format!("({x}, {y})"))
                        .collect::<Vec<_>>()
                } else {
                    self.labels
                        .iter()
                        .zip(&s.values)
                        .map(|(l, v)| {
                            format!("{l} {}", v.map_or_else(|| "—".into(), |v| v.to_string()))
                        })
                        .collect()
                };
                format!("{} · {}", s.name, values.join("  /  "))
            })
            .collect()
    }
}
#[derive(Default)]
struct SummaryPlan {
    continuous: bool,
    count: usize,
    display: bool,
    lines: Vec<String>,
    prompts: Vec<String>,
    switches: Vec<String>,
    last_context: String,
}
impl SummaryPlan {
    fn add(&mut self, n: &Node, d: usize, context: &str) -> Check<()> {
        self.count += 1;
        if d > 8 || self.count > 128 {
            return Err("Tree too large");
        }
        let line = match n {
            Node::Question(q) => {
                let question = q.prompt()?;
                if !context.is_empty()
                    && self.last_context != context
                    && !q.label.starts_with(context)
                {
                    self.prompts.push(format!("「{context}」"));
                }
                self.last_context = context.to_owned();
                self.prompts.push(question);
                return Ok(());
            }
            Node::Group {
                layout,
                title,
                children,
                active,
            } => {
                if !optional(title, 64) || children.is_empty() || *active >= children.len() {
                    return Err("Invalid group");
                }
                if !title.is_empty() {
                    self.lines.push(title.clone())
                }
                let switchable =
                    matches!(layout, Layout::Tabs | Layout::Accordion | Layout::Carousel);
                let context = if title.is_empty() { context } else { title };
                let start = self.lines.len();
                let group = self.switches.len();
                let first_prompt = self.prompts.len();
                for (i, c) in children.iter().enumerate() {
                    // Hidden branches count against all validation limits, but do not
                    // ask questions until the corresponding section is active.
                    let before = self.prompts.len();
                    let lines = self.lines.len();
                    let visible = self.display;
                    let switches = self.switches.len();
                    let old_context = self.last_context.clone();
                    self.add(c, d + 1, context)?;
                    if switchable && i != *active {
                        self.last_context = old_context;
                        self.switches.truncate(switches);
                        self.prompts.truncate(before);
                        self.lines.truncate(lines);
                        self.display = visible;
                    }
                }
                if switchable && children.len() > 1 {
                    // An option may expose its declared label, never a hidden
                    // child, its question, or a value taken from that child.
                    let noun = if *layout == Layout::Carousel {
                        "张"
                    } else {
                        "项"
                    };
                    let name = |i: usize| match &children[i] {
                        Node::Group { title, .. } if !title.is_empty() => title.clone(),
                        _ => format!("第 {} {noun}", i + 1),
                    };
                    let active_name = self
                        .lines
                        .get(start)
                        .or_else(|| {
                            self.prompts
                                .get(first_prompt..)?
                                .iter()
                                .find(|s| !s.starts_with('「'))
                        })
                        .and_then(|s| s.lines().next())
                        .map(|s| s.chars().take(36).collect::<String>())
                        .unwrap_or_else(|| name(*active));
                    let alternatives = (0..children.len())
                        .filter(|i| i != active)
                        .map(name)
                        .collect::<Vec<_>>()
                        .join("」或「");
                    let owner = if context.is_empty() || context == active_name {
                        String::new()
                    } else {
                        format!("{context} · ")
                    };
                    self.switches.insert(
                        group,
                        format!("• {owner}{active_name}　可选「{alternatives}」"),
                    );
                    self.lines.push(format!("还可查看「{alternatives}」。"));
                }
                return Ok(());
            }
            Node::Rule {} => return Ok(()),
            Node::Text { text, .. }
                if text.chars().count() <= 4096
                    && !text.trim().is_empty()
                    && text.lines().all(|s| optional(s, 4096)) =>
            {
                text.clone()
            }
            Node::Picture { alt, .. } if valid(alt, 64) => alt.clone(),
            Node::Metrics { items }
                if (1..=3).contains(&items.len())
                    && items
                        .iter()
                        .all(|m| valid(&m.label, 12) && valid(&m.value, 12)) =>
            {
                items
                    .iter()
                    .map(|m| format!("{} {}", m.label, m.value))
                    .collect::<Vec<_>>()
                    .join(" · ")
            }
            Node::Table(grid)
                if (1..=6).contains(&grid.columns.len())
                    && grid.rows.len() <= 120
                    && grid.columns.iter().all(|s| valid(s, 32))
                    && grid.rows.iter().all(|r| {
                        r.len() == grid.columns.len() && r.iter().all(|v| optional(v, 256))
                    }) =>
            {
                if grid.rows.len() > 5 && !self.continuous {
                    self.prompts.push(format!(
                        "共 {} 行。想看哪几行？可以直接回复范围，例如前五行。",
                        grid.rows.len()
                    ))
                }
                std::iter::once(&grid.columns)
                    .chain(&grid.rows)
                    .map(|r| r.join(" | "))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Node::Plot(p) => {
                p.check()?;
                format!("{}\n{}", p.title, p.entries().join("\n"))
            }
            _ => return Err("Invalid tree data"),
        };
        self.display = true;
        self.lines.push(line);
        Ok(())
    }
}
pub(super) fn normalize(value: &Value) -> Check<Value> {
    let tree: Tree = serde_json::from_value(value.clone()).map_err(|_| "Invalid component tree")?;
    tree.plan()?;
    serde_json::to_value(tree).map_err(|_| "Invalid component tree")
}

impl Tree {
    fn plan(&self) -> Check<SummaryPlan> {
        self.plan_for(false)
    }
    fn plan_for(&self, continuous: bool) -> Check<SummaryPlan> {
        if !valid(&self.title, 40) || self.children.is_empty() {
            return Err("Invalid tree");
        }
        let mut plan = SummaryPlan {
            continuous,
            ..Default::default()
        };
        for node in &self.children {
            plan.add(node, 1, "")?
        }
        if !plan.display && plan.prompts.is_empty() && plan.switches.is_empty() {
            return Err("Empty tree");
        }
        Ok(plan)
    }
    fn card(&self, limit: usize, demo: bool) -> Option<(Option<Value>, Vec<String>)> {
        let mut components = vec![];
        let mut body = None;
        let children = match self.children.as_slice() {
            [Node::Group {
                layout: Layout::Card,
                title,
                children,
                ..
            }] if title.is_empty() => children,
            _ => &self.children,
        };
        let mut title = self.title.clone();
        for (i, c) in children.iter().enumerate() {
            let part = match c {
                Node::Text {
                    style: Style::Title,
                    text,
                } if i == 0 && valid(text, 40) => {
                    title.clone_from(text);
                    continue;
                }

                Node::Text {
                    text,
                    style: Style::Body,
                } if components.is_empty() && body.is_none() && valid(text, 240) => {
                    body = Some(text.clone());
                    continue;
                }
                Node::Table(t) => Component::Table(t.clone()),
                Node::Metrics { items } => Component::Metrics {
                    items: items.clone(),
                },
                Node::Plot(p)
                    if p.kind == Kind::Line
                        && p.series.len() == 1
                        && p.labels.len() >= 2
                        && p.variant.unwrap_or(Variant::Standard) == Variant::Standard =>
                {
                    Component::Chart(Chart {
                        title: p.title.clone(),
                        labels: p.labels.clone(),
                        values: p.series[0].values.iter().copied().collect::<Option<_>>()?,
                    })
                }
                _ => return None,
            };
            if components
                .iter()
                .any(|p| std::mem::discriminant(p) == std::mem::discriminant(&part))
            {
                return None;
            }
            components.push(part)
        }
        let report = Report {
            summary: Summary {
                body: body.unwrap_or_else(|| title.clone()),
                title,
            },
            components,
            choices: vec![],
        };
        Some(feishu_card::build(&report, &report.lines(), limit, demo))
    }
    pub(super) fn preview(
        &self,
        feishu: &ImChannelCapabilities,
        weixin: &ImChannelCapabilities,
        first: usize,
        pages: usize,
    ) -> Check<Value> {
        let mut plan = self.plan()?;
        let card = native_limit(feishu, "native_card", 24 * 1024).and_then(|n| self.card(n, true));
        let (card, warnings) =
            card.unwrap_or_else(|| (None, vec!["该组合暂无完整飞书映射。".into()]));
        let result = if !plan.display {
            Err("interaction_only")
        } else if pages == 0 {
            Err("disabled")
        } else if let Some(n) = native_limit(weixin, "image", 10 * 1024 * 1024) {
            render_tree(self, first, pages.min(3), n)
        } else {
            Err("unsupported")
        };
        let (image_status, total, next, limit, images) = match result {
            Ok(b) => (
                if b.next.is_some() {
                    "partial"
                } else {
                    "rendered"
                },
                Some(b.total),
                b.next,
                b.limit,
                b.images,
            ),
            Err("invalid_page") => return Err("Requested page exceeds the measured tree"),
            Err(reason) => (reason, None, None, None, vec![]),
        };
        let images = images
            .into_iter()
            .map(|v| STANDARD.encode(v))
            .collect::<Vec<_>>();
        let page_message = total.filter(|n| *n > 1).map(|n| {
            let end = first + images.len() - 1;
            let range = if end == first {
                first.to_string()
            } else {
                format!("{first} 至 {end}")
            };
            format!("共 {n} 页，本次为第 {range} 页。想看哪一页？可直接回复页码。当前为只读预览。")
        });
        if !plan.prompts.is_empty() || !plan.switches.is_empty() {
            plan.prompts
                .push("当前为只读预览，回复不会提交或执行操作。".into())
        }
        let prompts = plan.prompts.join("\n");
        let reply = if plan.switches.is_empty() {
            prompts.clone()
        } else {
            format!(
                "想换个内容？请回复要看的名称或序号。\n{}\n{prompts}",
                plan.switches.join("\n")
            )
        };
        let text = std::iter::once(self.title.as_str())
            .chain(plan.lines.iter().map(String::as_str))
            .chain(std::iter::once(prompts.as_str()))
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok(
            json!({"web":{"summary":{"title":self.title,"body":""},"components":[],"choices":[],"tree":self},"text":text,"reply":reply,"display":plan.display,"image_status":image_status,"first_page":first,"total_pages":total,"next_page":next,"batch_limit":limit,"page_message":page_message,"images":images,"feishu":card,"feishu_warnings":warnings}),
        )
    }
}

/// Render the same normalized tree as the business application, without the
/// preview envelope, base64 conversion, demo labels or simulated callbacks.
pub(crate) enum PluginView {
    Card(Value),
    Report { text: String, png: Option<Vec<u8>> },
}
pub(crate) fn plugin_view(
    value: Value,
    caps: &ImChannelCapabilities,
    allow_png: bool,
) -> Option<PluginView> {
    let tree: Tree = serde_json::from_value(value).ok()?;
    let mut plan = tree.plan_for(true).ok()?;
    if let Some((Some(card), warnings)) =
        native_limit(caps, "native_card", 24 * 1024).and_then(|n| tree.card(n, false))
    {
        if warnings.is_empty() {
            return Some(PluginView::Card(card));
        }
    }
    let interactive = !plan.switches.is_empty() || !plan.prompts.is_empty();
    let png = if allow_png && plan.display && !interactive {
        native_limit(caps, "image", 10 * 1024 * 1024)
            .and_then(|n| render_tree(&tree, 1, 1, n).ok())
            .filter(|b| b.total == 1)
            .and_then(|mut b| b.images.pop())
    } else {
        None
    };
    if interactive {
        plan.prompts
            .push("以上为只读内容。回复不会自动提交或执行操作。".into());
    }
    let text = std::iter::once(tree.title)
        .chain(plan.lines)
        .chain(plan.switches)
        .chain(plan.prompts)
        .collect::<Vec<_>>()
        .join("\n");
    Some(PluginView::Report { text, png })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tree(nodes: Value) -> Tree {
        serde_json::from_value(json!({"title":"Preview","children":nodes})).unwrap()
    }
    #[test]
    fn view_preview_tree_checks_shape_and_limits() {
        for invalid in [
            json!({"type":"Rule","action":"run"}),
            json!({"type":"Picture","asset":"https://bad","alt":"no"}),
            json!({"type":"Question","label":"ask","kind":"select","file_key":"abc"}),
            json!({"type":"Plot","title":"test","kind":"script","series":[]}),
            json!({"type":"Question","kind":"button","label":"ask","action":"run"}),
        ] {
            assert!(serde_json::from_value::<Node>(invalid).is_err())
        }
        for invalid in [
            json!({"type":"Question","kind":"select","label":"Choose","options":["a","a"]}),
            json!({"type":"Question","kind":"radio","label":"Choose","options":["a"],"current":["b"]}),
            json!({"type":"Question","kind":"slider","label":"Choose","range":[0,12,0]}),
            json!({"type":"Text","text":"https://bad","style":"body"}),
            json!({"type":"Table","columns":["a"],"rows":[["a","b"]]}),
            json!({"type":"Plot","title":"X","kind":"pie","labels":["a"],"series":[{"name":"N","values":[-1]}]}),
            json!({"type":"Plot","title":"X","kind":"line","labels":["a"],"series":[{"name":"N","values":[null]}]}),
            json!({"type":"Plot","title":"X","kind":"bar","labels":["a"],"series":[{"name":"N","values":[1,2]}]}),
            json!({"type":"Plot","title":"X","kind":"scatter","series":[{"name":"N","points":[[1,1000000]]}]}),
            json!({"type":"Group","layout":"card","children":[]}),
        ] {
            assert!(tree(json!([invalid])).plan().is_err())
        }
        assert!(tree(json!([])).plan().is_err());
        assert!(tree(json!(vec![json!({"type":"Rule"}); 129]))
            .plan()
            .is_err());
    }
    #[test]
    fn view_preview_question_is_language_only_and_uses_current_selection() {
        let v = tree(json!([{"type":"Group","layout":"form","children":[
         {"type":"Question","kind":"radio","label":"How often?","options":["daily","weekly","never"],"disabled":["never"],"current":["weekly"]},
         {"type":"Question","kind":"input","required":true,"label":"Name","min_length":2},
         {"type":"Question","kind":"date","label":"Date"},{"type":"Question","kind":"dateRange","label":"Period"},
         {"type":"Question","kind":"slider","label":"Limit","range":[0,50,5],"current":["10"]},
         {"type":"Question","kind":"check","label":"Days","options":["A","B"]},
         {"type":"Question","kind":"button","label":"Done?","options":["OK"],"disabled":["OK"]}
        ]}]));
        let plan = v.plan().unwrap();
        assert!(!plan.display);
        let text = plan.prompts.join(" ");
        assert!(
            text.contains("当前为weekly")
                && text.contains("daily或weekly")
                && !text.contains("never")
        );
        assert!(
            text.contains("至少写 2 个字") && text.contains("没有可选项") && text.contains("多选")
        );
    }
    #[test]
    fn view_preview_raster_tree_charts_and_children() {
        let mut hashes = std::collections::HashSet::new();
        for (kind, variant) in [
            ("line", "standard"),
            ("line", "step"),
            ("area", "standard"),
            ("bar", "stacked"),
            ("horizontalBar", "standard"),
            ("radar", "standard"),
            ("pie", "standard"),
            ("pie", "donut"),
            ("pie", "semiDonut"),
            ("radial", "standard"),
            ("singleStackedBar", "standard"),
            ("scatter", "standard"),
        ] {
            let mut p = json!({"type":"Plot","title":"Value","kind":kind,"variant":variant,"labels":["a","b","c"],"series":[{"name":"Amount","values":[18,26,11]}]});
            if kind == "scatter" {
                p["labels"] = json!([]);
                p["series"] = json!([{"name":"Solar","points":[[-2,-999999],[0,0],[1,999999]]}])
            }
            if matches!(kind, "bar" | "area" | "horizontalBar" | "line") {
                p["series"] =
                    json!([{"name":"A","values":[-10,4,9]},{"name":"B","values":[-4,null,3]}])
            }
            let v = tree(json!([p]));
            v.plan().unwrap();
            let png = render_tree(&v, 1, 1, 10 * 1024 * 1024).expect(kind).images;
            assert_eq!(png.len(), 1);
            assert_eq!(&png[0][..4], b"\x89PNG");
            assert!(hashes.insert(png[0].clone()));
        }
        let v = tree(
            json!([{"type":"Group","layout":"tabs","title":"A","children":[{"type":"Text","style":"markdown","text":"**A**\nB"},{"type":"Text","style":"code","text":"C"}]},{"type":"Rule"},{"type":"Picture","asset":"dawn","alt":"Landscape"},{"type":"Metrics","items":[{"label":"X","value":"+2"}]},{"type":"Table","columns":["Code"],"rows":[["abc"]]}]),
        );
        assert!(v.plan().unwrap().display);
        assert!(render_tree(&v, 1, 0, 1000).unwrap_err() == "disabled");
        assert!(render_tree(&v, 1, 2, 1).unwrap_err() == "image_bytes");
        assert!(v.card(24000, true).is_none());
    }

    fn run(nodes: Value, pages: usize) -> Value {
        let caps = super::super::tests::caps(10 * 1024 * 1024);
        let v: ViewSpec = serde_json::from_value(
            json!({"version":1,"view":{"type":"Tree","title":"Monthly","children":nodes}}),
        )
        .unwrap();
        preview(v, &caps, &caps, pages).unwrap()
    }
    #[test]
    fn plugin_reply_mixed_data_keeps_the_visible_question_as_text() {
        let caps = super::super::tests::caps(10 * 1024 * 1024);
        let tree = json!({"title":"Reading","children":[
            {"type":"Group","layout":"tabs","children":[
                {"type":"Text","style":"body","text":"ACTIVE"},
                {"type":"Text","style":"body","text":"HIDDEN"}]},
            {"type":"Question","kind":"options","label":"Which?","options":["A","B"],"current":["A"]}
        ]});
        let Some(PluginView::Report { text, png: None }) = plugin_view(tree, &caps, true) else {
            panic!("expected plain text")
        };
        assert!(
            text.contains("ACTIVE")
                && !text.contains("HIDDEN")
                && text.contains("A或B")
                && text.contains("只读")
        );
    }

    #[test]
    fn view_preview_tree_same_input_controls_render_and_language() {
        let q = json!({"type":"Question","label":"Choose","kind":"options","options":["A","B"],"current":["A"]});
        let output = run(json!([q]), 3);
        assert!(output["images"].as_array().unwrap().is_empty());
        assert!(output["reply"].as_str().unwrap().contains("A或B"));
        assert_eq!(output["web"]["tree"]["children"][0]["current"][0], "A");
        assert!(output["feishu"].is_null());
        let mut line = json!({"type":"Plot","title":"Output","kind":"line","labels":["one","two"],"series":[{"name":"Energy","values":[-55,3]}]});
        let before = run(json!([line, q]), 1);
        line["series"][0]["values"][1] = json!(90);
        let after = run(json!([line, q]), 1);
        assert_eq!(
            after["web"]["tree"]["children"][0]["series"][0]["values"][1],
            90
        );
        assert_ne!(before["text"], after["text"]);
        assert_eq!(before["image_status"], "rendered");
        assert_eq!(after["image_status"], "rendered");
        assert_ne!(before["images"], after["images"]);
        let v = run(
            json!([{"type":"Text","style":"title","text":"A"},{"type":"Text","style":"body","text":"B"},line,{"type":"Metrics","items":[{"label":"Balance","value":"4"}]},{"type":"Table","columns":["Date"],"rows":[["today"]]}]),
            0,
        );
        assert_eq!(v["feishu"]["body"]["elements"][1]["tag"], "chart");
        assert_eq!(v["feishu"]["body"]["elements"][2]["tag"], "column_set");
        assert_eq!(v["feishu"]["body"]["elements"][3]["tag"], "table");
        let repeated = run(json!([line, line]), 0);
        assert!(repeated["feishu"].is_null());
    }
    #[test]
    fn view_preview_active_content_only_and_image_reasons() {
        for layout in ["tabs", "accordion", "carousel"] {
            let group = |hidden: &str| {
                json!([{
                    "type":"Group","layout":layout,"active":1,"children":[
                        {"type":"Group","layout":"stack","children":[
                            {"type":"Text","text":hidden,"style":"body"},
                            {"type":"Question","label":"Private","kind":"input"}
                        ]},
                        {"type":"Text","text":"ACTIVE","style":"body"}
                    ]
                }])
            };
            let first = run(group("HIDDEN"), 1);
            assert_eq!(first["image_status"], "rendered");
            assert_eq!(first["images"].as_array().unwrap().len(), 1);
            assert!(first["text"].as_str().unwrap().contains("ACTIVE"));
            for v in ["text", "reply"] {
                let t = first[v].as_str().unwrap();
                assert!(!t.contains("HIDDEN") && !t.contains("Private"));
            }
            assert_eq!(first["images"], run(group("DIFFERENT"), 1)["images"]);
            assert_eq!(run(group("HIDDEN"), 0)["image_status"], "disabled");
            assert!(tree(group("https://invalid")).plan().is_err());
        }
        let photo = json!({"type":"Picture","alt":"lake","asset":"lake"});
        let too_many = run(json!(vec![photo; 25]), 3);
        assert_eq!(too_many["image_status"], "partial");
        assert_eq!(too_many["images"].as_array().unwrap().len(), 3);
        assert_eq!(too_many["next_page"], 4);
        assert_eq!(
            too_many["text"].as_str().unwrap().matches("lake").count(),
            25
        );
        let question = run(json!([{"type":"Question","kind":"date","label":"When"}]), 3);
        assert_eq!(question["image_status"], "interaction_only");
        let missing = run(
            json!([{"type":"Text","text":"\u{10ffff}","style":"body"}]),
            1,
        );
        assert_eq!(missing["image_status"], "missing_glyph");
    }

    #[test]
    fn view_preview_tree_pagination_and_bounds() {
        let rows = vec![vec!["sample", "1"]; 45];
        let grid = json!({"type":"Table","columns":["Name","Amount"],"rows":rows});
        let one = run(json!([grid]), 1);
        assert_eq!(one["images"].as_array().unwrap().len(), 1);
        assert!(one["reply"].as_str().unwrap().contains("45"));
        let three = run(json!([grid]), 3);
        assert_eq!(one["image_status"], "partial");
        assert_eq!(one["next_page"], 2);
        assert_eq!(three["image_status"], "rendered");
        assert_eq!(three["images"].as_array().unwrap().len(), 2);
        let t = tree(
            json!([{"type":"Group","layout":"accordion","active":1,"children":[{"type":"Question","kind":"input","label":"Hidden"},{"type":"Group","layout":"section","title":"Visible","children":[{"type":"Text","style":"warning","text":"Visible"}]}]}]),
        );
        let plan = t.plan().unwrap();
        assert!(plan.display && !plan.prompts.join(" ").contains("Hidden"));
        let mut all = vec![];
        for style in [
            "metric", "muted", "strong", "heading", "code", "success", "warning", "strike", "info",
            "tag", "error", "body",
        ] {
            all.push(json!({"type":"Text","style":style,"text":"sample"}))
        }
        for asset in ["dawn", "lake", "sunset"] {
            all.push(json!({"type":"Picture","asset":asset,"alt":"sample"}))
        }
        let mut all = tree(json!(all));
        all.plan().unwrap();
        let pages = render_tree(&all, 1, 3, 10 * 1024 * 1024).unwrap().images;
        // Grouped text frees enough space for four photos. A fifth must
        // still break the page and should not be orphaned.
        assert_eq!(pages.len(), 1);
        all.children.push(Node::Picture {
            asset: Asset::Lake,
            alt: "another".into(),
        });
        let four = render_tree(&all, 1, 1, 10 * 1024 * 1024).unwrap();
        assert_eq!((four.total, four.images.len()), (1, 1));
        all.children.push(Node::Picture {
            asset: Asset::Dawn,
            alt: "last".into(),
        });
        let first = render_tree(&all, 1, 1, 10 * 1024 * 1024).unwrap();
        assert_eq!(
            (first.total, first.next, first.images.len()),
            (2, Some(2), 1)
        );
        let second = render_tree(&all, 2, 3, 10 * 1024 * 1024).unwrap();
        assert_eq!(second.next, None);
        let both = render_tree(&all, 1, 3, 10 * 1024 * 1024).unwrap();
        assert_eq!(both.images, [first.images, second.images].concat());
        assert_eq!(
            render_tree(&all, 3, 3, 10 * 1024 * 1024).unwrap_err(),
            "invalid_page"
        );
    }

    #[test]
    fn view_preview_tree_keeps_nested_layout_order_and_uses_actual_rows() {
        let label = |v: &str| json!({"type":"Text","style":"body","text":v});
        let row = json!({"type":"Group","layout":"row","children":[label("North"),label("South"),label("East"),label(&"very long ".repeat(10))]});
        let list =
            json!({"type":"Group","layout":"list","children":[label("First"),label("2. Second")]});
        let output = run(
            json!([{"type":"Group","layout":"section","title":"Area","children":[{"type":"Group","layout":"card","children":[row,list]}]}]),
            1,
        );
        assert_eq!(output["image_status"], "rendered");
        assert!(output["text"].as_str().unwrap().contains("North\n\nSouth"));
        let plan = tree(
            json!([{"type":"Text","style":"body","text":"a\n".repeat(2047)},{"type":"Text","style":"body","text":"a\n".repeat(2047)},{"type":"Text","style":"body","text":"a\n".repeat(2047)}]),
        );
        assert_eq!(render_tree(&plan, 1, 1, 200).unwrap_err(), "plan_limit");
    }

    #[test]
    fn view_preview_switches_describe_only_visible_context_and_public_option_names() {
        let result = run(
            json!([{"type":"Group","title":"Tasks","layout":"tabs","children":[
                {"type":"Group","layout":"card","children":[{"type":"Text","text":"Now","style":"heading"},
                    {"type":"Question","kind":"radio","label":"Choose","options":["A","B"],"disabled":["B"],"current":["A"]},
                    {"type":"Question","kind":"input","label":"Notes?"}]},
                {"type":"Group","title":"Later","layout":"carousel","children":[
                    {"type":"Text","text":"SECRET","style":"body"},
                    {"type":"Group","title":"PRIVATE","layout":"card","children":[{"type":"Question","kind":"input","label":"Hidden"}]}]}
            ]}]),
            0,
        );
        let reply = result["reply"].as_str().unwrap();
        assert!(reply.contains("Tasks · Now") && reply.contains("Later"));
        assert_eq!(reply.matches("「Tasks」").count(), 1);
        assert!(reply.contains("当前为A") && !reply.contains("B"));
        for key in ["text", "reply"] {
            let contents = result[key].as_str().unwrap();
            for hidden in ["PRIVATE", "SECRET", "Hidden"] {
                assert!(!contents.contains(hidden));
            }
        }
    }
}
