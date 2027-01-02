use super::*;
use manifest::ViewKind;

pub(super) fn reference<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(super) fn validate(m: &Manifest) -> Result<()> {
    for source in &m.views {
        let Some(id) = &source.paired_tree else {
            continue;
        };
        ensure(
            source.kind == ViewKind::React,
            "pairedTree requires a React source",
        )?;
        let target = m
            .views
            .iter()
            .find(|v| &v.id == id)
            .ok_or(Error::Invalid("pairedTree target not found in views"))?;
        ensure(
            target.kind == ViewKind::Tree && target.paired_tree.is_none(),
            "pairedTree must point directly to a Tree",
        )?;
        ensure(
            source.query == target.query,
            "pairedTree must use the same read query",
        )?;
        let mut a = source.actions.clone();
        let mut b = target.actions.clone();
        a.sort();
        b.sort();
        ensure(
            a == b && manifest::unique(a.iter().map(String::as_str)),
            "pairedTree must have the same unique actions",
        )?;
    }
    Ok(())
}

// Resolve both ends against the role-filtered catalog, never the package's
// raw view list. No alternate read, field selection or HTML fallback.
pub(super) fn resolve<'a>(detail: &'a Value, id: &str) -> Result<&'a Value> {
    let views = detail["views"].as_array().ok_or(Error::Denied)?;
    let find = |id: &str| views.iter().find(|v| v["id"] == id).ok_or(Error::Denied);
    let source = find(id)?;
    if source["kind"] == "tree" {
        return Ok(source);
    }
    let paired = source["pairedTree"].as_str().ok_or(Error::Invalid(
        "No standard report for this view. Open the authorized Web view.",
    ))?;
    let target = find(paired)?;
    if source["kind"] != "react" || target["kind"] != "tree" || source["query"] != target["query"] {
        return Err(Error::Denied);
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn package_value() -> Value {
        json!({"manifest":serde_json::from_str::<Value>(include_str!("../../../../examples/plugins/reading/manifest.json")).unwrap(),
    "script":include_str!("../../../../examples/plugins/reading/main.js"),"react":include_str!("../../../../examples/plugins/reading/view.js")})
    }
    #[test]
    fn pairs_are_local_immutable_and_share_permissions() {
        let validate = |p| verify_package(p, None, 0);
        let original = package_value();
        validate(original.clone()).unwrap();
        for (index, key, value) in [
            (0, "pairedTree", json!("missing")),
            (0, "pairedTree", Value::Null),
            (0, "pairedTree", json!("journal")),
            (1, "pairedTree", json!("journal")),
            (1, "actions", json!([])),
            (0, "pairedTree", json!({"view":"report","instance":"other"})),
            (0, "fields", json!(["private"])),
            (1, "version", json!(99)),
            (1, "query", json!("record")),
            (
                1,
                "components",
                json!([{"type":"form","action":"admin","label":"bad"}]),
            ),
        ] {
            let mut p = original.clone();
            p["manifest"]["views"][index][key] = value;
            assert!(validate(p).is_err(), "{key}");
        }
        let mut p = original;
        let mut other = p["manifest"]["actions"][0].clone();
        other["id"] = json!("other");
        p["manifest"]["actions"].as_array_mut().unwrap().push(other);
        p["script"] = json!(format!(
            "({{...({}),other(){{}}}})",
            p["script"].as_str().unwrap()
        ));
        p["manifest"]["views"][1]["query"] = json!("other");
        assert!(validate(p).unwrap_err().contains("same read query"));
    }
    #[test]
    fn only_visible_pairs_resolve() {
        let mut catalog = package_value()["manifest"].clone();
        assert_eq!(resolve(&catalog, "journal").unwrap()["id"], "report");
        catalog["views"][1]["query"] = json!("secret");
        assert!(resolve(&catalog, "journal").is_err());
        catalog["views"].as_array_mut().unwrap().pop();
        assert!(resolve(&catalog, "journal").is_err());
        catalog["views"][0]
            .as_object_mut()
            .unwrap()
            .remove("pairedTree");
        assert!(resolve(&catalog, "journal")
            .err()
            .unwrap()
            .to_string()
            .contains("No standard report"));
        assert!(resolve(&catalog, "private").is_err());
    }
}
