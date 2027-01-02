//! Versioned authoring hints. Rendering and authorization stay in the host.
use super::*;
use std::sync::LazyLock;

static REGISTRY: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("components.json")).expect("embedded component registry")
});

/// Public metadata only. No package, credential, or provider lookup.
pub fn components(name: Option<&str>, channel: Option<&str>) -> std::result::Result<Value, String> {
    let mut result = REGISTRY.clone();
    if let Some(key) = channel {
        if !result["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == key)
        {
            return Err("unknown channel: use web, wechat, feishu, svg or text".into());
        }
        result["channels"] = json!([key]);
    }
    let rows = result["components"].as_array_mut().unwrap();
    rows.retain(|row| name.is_none_or(|key| row["name"] == key));
    if rows.is_empty() {
        return Err("unknown component (case sensitive)".into());
    }
    if let Some(key) = channel {
        for row in rows {
            row["support"]
                .as_object_mut()
                .unwrap()
                .retain(|k, _| k == key);
        }
    }
    Ok(result)
}

// Analyze only normalized trees from the same member's authorized query. Do
// not include business values or claims about live transport availability.
pub(super) fn inspect(tree: &Value) -> Result<Value> {
    fn visit(node: &Value, used: &mut std::collections::BTreeSet<String>) -> Result<()> {
        let name = node["type"]
            .as_str()
            .ok_or(Error::Invalid("missing Tree type"))?;
        let row = REGISTRY["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["surface"] == "tree" && r["name"] == name)
            .ok_or(Error::Invalid("unregistered Tree node"))?;
        if let Some(enums) = row["values"].as_object() {
            for (field, variants) in enums {
                let value = &node[field];
                if value.is_null() && field == "variant" {
                    continue;
                }
                ensure(
                    variants.as_array().unwrap().contains(value),
                    "unregistered Tree variant",
                )?;
            }
        }
        used.insert(name.to_owned());
        if let Some(children) = node["children"].as_array() {
            for child in children {
                visit(child, used)?;
            }
        }
        Ok(())
    }
    let mut used = std::collections::BTreeSet::new();
    for child in tree["children"]
        .as_array()
        .ok_or(Error::Invalid("missing Tree children"))?
    {
        visit(child, &mut used)?;
    }
    Ok(json!({"registry":REGISTRY["version"],"components":used}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_and_examples_are_versioned() {
        let subset = components(Some("Plot"), Some("svg")).unwrap();
        assert_eq!(subset["version"], 1);
        assert_eq!(subset["components"].as_array().unwrap().len(), 1);
        assert_eq!(
            subset["components"][0]["support"],
            json!({"svg":"conditional"})
        );
        assert!(components(None, Some("shell")).is_err());
        assert!(components(Some("iframe"), None).is_err());
        for item in REGISTRY["components"].as_array().unwrap() {
            if item["surface"] == "tree" {
                let mut nodes = json!([item["example"]]);
                if item["name"] == "Rule" {
                    nodes
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"type":"Text","style":"body","text":"Book"}));
                }
                let normal = crate::im_gateway::view_preview::normalize_tree(
                    &json!({"title":"Log","children":nodes}),
                )
                .unwrap();
                let report = inspect(&normal).unwrap();
                assert!(report["components"]
                    .as_array()
                    .unwrap()
                    .contains(&item["name"]));
            }
        }
        assert!(inspect(&json!({"children":[{"type":"HTML"}]})).is_err());
        assert!(inspect(&json!({"children":[{"type":"Text","style":"script"}]})).is_err());
    }
}
