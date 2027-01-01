//! Exercise the actual read-only delivery renderers. Never contact a provider.
use super::{plugin_view, tests::caps, PluginView};
use serde_json::{json, Value};

fn probe(nodes: Value, channel: &str) -> (bool, String) {
    let mut limits = caps(10 * 1024 * 1024);
    limits.send.parts.retain(|k, _| {
        matches!(
            (channel, k.as_str()),
            ("wechat", "image") | ("feishu", "native_card")
        )
    });
    let tree = json!({"title":"Reading","children":nodes});
    super::normalize_tree(&tree).unwrap();
    match plugin_view(tree, &limits, true).unwrap() {
        PluginView::Card(card) => (true, card.to_string()),
        PluginView::Report { text, png } => {
            if let Some(bytes) = &png {
                assert!(bytes.starts_with(b"\x89PNG"))
            }
            (png.is_some(), text)
        }
    }
}

#[test]
fn view_preview_registry_real_delivery_matrix() {
    let registry = crate::plugins::components(None, None).unwrap();
    let glyphs = probe(
        json!([{"type":"Text","style":"body","text":"Books"}]),
        "wechat",
    )
    .0;
    let mut count = 0;
    for row in registry["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["surface"] == "tree")
    {
        count += 1;
        let mut nodes = json!([row["example"]]);
        if row["name"] == "Rule" {
            nodes
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"Text","style":"body","text":"Books"}))
        }
        let card = probe(nodes.clone(), "feishu").0;
        let (png, plain) = probe(nodes.clone(), "wechat");
        let (native, text) = probe(nodes, "text");
        assert_eq!(plain, text);
        assert!(!native && text.len() > "Reading".len());
        assert_eq!(
            card,
            row["support"]["feishu"] == "conditional",
            "{}",
            row["name"]
        );
        if glyphs {
            assert_eq!(
                png,
                row["support"]["wechat"] == "conditional",
                "{}",
                row["name"]
            );
        }
        eprintln!("{} card={card} png={png} text=true", row["name"]);
    }
    assert_eq!(count, 8);
}

#[test]
fn view_preview_registry_hidden_long_and_missing_glyphs() {
    let hidden = json!([{"type":"Group","layout":"tabs","children":[
    {"type":"Text","style":"body","text":"Selected"},
    {"type":"Text","style":"body","text":"Private"}]}]);
    for channel in ["wechat", "feishu", "text"] {
        let (image, text) = probe(hidden.clone(), channel);
        assert!(!image && text.contains("Selected") && !text.contains("Private"));
    }
    let missing = json!([{"type":"Text","style":"body","text":"Missing \u{10ffff}"}]);
    let (image, text) = probe(missing, "wechat");
    assert!(!image && text.contains("Missing"));
    let rows: Vec<_> = (0..120)
        .map(|i| vec![format!("{i}-{}", "x".repeat(230))])
        .collect();
    for channel in ["wechat", "feishu"] {
        let (image, text) = probe(
            json!([{"type":"Table","columns":["Title"],"rows":rows}]),
            channel,
        );
        assert!(!image && text.contains("119-"));
    }
}

#[test]
fn view_preview_registry_enums_match_the_parser() {
    use super::tree::*;
    for (name, key, actual) in [
        ("Text", "style", json!(Style::VARIANTS)),
        ("Group", "layout", json!(Layout::VARIANTS)),
        ("Picture", "asset", json!(Asset::VARIANTS)),
        ("Question", "kind", json!(Field::VARIANTS)),
        ("Plot", "kind", json!(Kind::VARIANTS)),
        ("Plot", "variant", json!(Variant::VARIANTS)),
    ] {
        let item = crate::plugins::components(Some(name), None).unwrap();
        assert_eq!(item["components"][0]["values"][key], actual);
    }
}
