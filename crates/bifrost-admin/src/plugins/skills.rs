//! Package documentation is untrusted data. The host never interprets its
//! contents as code, instructions to delegate, or a request for an ACL.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    instance: Option<String>,
    query: Option<String>,
    path: Option<String>,
    #[serde(default)]
    offset: usize,
}

#[derive(Serialize)]
struct Metadata<'a> {
    name: &'a str,
    description: &'a str,
    actions: Vec<&'a str>,
    path: &'a str,
    files: Vec<&'a str>,
}

fn root(path: &str) -> Result<String> {
    ensure(path.len() <= 192, "invalid skill path")?;
    let parts: Vec<_> = path.split('/').collect();
    let sub = |name: &str| id(name) && !matches!(name, "workflows" | "examples" | "references");
    let prefix = match parts.as_slice() {
        ["skills", "SKILL.md"] => "skills".to_owned(),
        ["skills", name, "SKILL.md"] if sub(name) => format!("skills/{name}"),
        ["skills", "examples" | "workflows" | "references", leaf] if doc(leaf) => {
            "skills".to_owned()
        }
        ["skills", name, "examples" | "workflows" | "references", leaf]
            if sub(name) && doc(leaf) =>
        {
            format!("skills/{name}")
        }
        _ => return Err(Error::Invalid("invalid skill path")),
    };
    Ok(format!("{prefix}/SKILL.md"))
}
fn doc(name: &str) -> bool {
    name.strip_suffix(".md").is_some_and(id) && name != "SKILL.md"
}

// A deliberately small, line-based front matter format. No YAML evaluation.
fn parse<'a>(path: &'a str, text: &'a str) -> Result<Metadata<'a>> {
    let bad = Error::Invalid("expected skill name, description and actions");
    let mut lines = text.lines();
    ensure(lines.next() == Some("---"), "missing skill metadata")?;
    let mut fields = BTreeMap::new();
    for _ in 0..3 {
        let (k, v) = lines
            .next()
            .and_then(|line| line.split_once(':'))
            .ok_or(Error::Invalid("invalid skill metadata"))?;
        fields.insert(k.trim(), v.trim());
    }
    let (Some(&name), Some(&description), Some(&actions)) = (
        fields.get("name"),
        fields.get("description"),
        fields.get("actions"),
    ) else {
        return Err(bad);
    };
    let actions: Vec<_> = actions.split(',').map(str::trim).collect();
    let mut seen = BTreeSet::new();
    ensure(
        id(name)
            && !description.is_empty()
            && description.len() <= 320
            && !description.chars().any(char::is_control)
            && actions.len() <= 16
            && actions.iter().all(|a| id(a) && seen.insert(*a))
            && lines.next() == Some("---")
            && lines.any(|l| !l.trim().is_empty()),
        "invalid skill metadata or body",
    )?;
    Ok(Metadata {
        name,
        description,
        actions,
        path,
        files: Vec::new(),
    })
}

fn index<'a>(
    manifest: &Manifest,
    files: &'a BTreeMap<String, String>,
) -> Result<Vec<Metadata<'a>>> {
    ensure(
        files.len() <= 32 && files.values().map(String::len).sum::<usize>() <= 128 * 1024,
        "skill bundle too large",
    )?;
    let mut docs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (path, text) in files {
        ensure(
            !text.trim().is_empty() && text.len() <= 32 * 1024 && !text.contains('\0'),
            "invalid skill document",
        )?;
        let entry = root(path)?;
        if entry != *path {
            ensure(files.contains_key(&entry), "missing SKILL.md")?;
            docs.entry(entry).or_default().push(path);
        }
    }
    let mut names = BTreeSet::new();
    let mut result = Vec::new();
    for (path, text) in files.iter().filter(|(p, _)| p.ends_with("/SKILL.md")) {
        let mut meta = parse(path, text)?;
        ensure(names.insert(meta.name), "duplicate skill name")?;
        for action in &meta.actions {
            manifest.action(action)?;
        }
        meta.files = docs.remove(path).unwrap_or_default();
        result.push(meta);
    }
    Ok(result)
}
pub(super) fn validate(p: &Package) -> Result<()> {
    index(&p.manifest, &p.skills)?;
    Ok(())
}

fn search(db: &Connection, actor: &Actor, req: &Search) -> Result<Value> {
    const PAGE: usize = 24;
    let query = req.query.as_deref().unwrap_or("");
    ensure(
        query.len() <= 128
            && (req.path.is_none()
                || (req.instance.is_some() && query.is_empty() && req.offset == 0)),
        "specify only instance and path when loading a skill",
    )?;
    if let Some(path) = &req.path {
        root(path)?;
    }
    let query = query.to_lowercase();
    let mut found = Vec::new();
    let mut skip = req.offset;
    let mut stmt=db.prepare("SELECT i.instance,d.plugin FROM instances i JOIN definitions d USING(plugin)
        WHERE enabled=1 AND package IS NOT NULL AND (?1 IS NULL OR i.instance=?1) ORDER BY d.plugin,i.instance")?;
    let mut entries = stmt.query([&req.instance])?;
    let mut visible = false;
    let mut cached = None;
    while let Some(row) = entries.next()? {
        let instance: String = row.get(0)?;
        let permissions = if actor.role == "owner" {
            Vec::new()
        } else {
            match actor.allowed(db, &instance) {
                Ok(p) => p,
                Err(Error::Denied) => continue,
                Err(e) => return Err(e),
            }
        };
        visible = true;
        let plugin: String = row.get(1)?;
        // Do not materialize scripts, views or instance state. Keep only one
        // authorized plugin's docs at a time, even when it has many instances.
        if cached
            .as_ref()
            .is_none_or(|(key, _, _): &(String, Manifest, BTreeMap<String, String>)| key != &plugin)
        {
            let (manifest,files):(String,String)=db.query_row("SELECT manifest,coalesce(json_extract(package,'$.skills'),'{}') FROM definitions WHERE plugin=?",[&plugin],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let m: Manifest = serde_json::from_str(&manifest)?;
            m.compatible()?;
            cached = Some((plugin, m, serde_json::from_str(&files)?));
        }
        let (_, m, files) = cached.as_ref().ok_or(Error::Denied)?;
        for meta in index(m, files)? {
            if !meta
                .actions
                .iter()
                .all(|id| m.action(id).is_ok_and(|a| actor.allows(&permissions, a)))
            {
                continue;
            }
            if let Some(path) = &req.path {
                if path == meta.path || meta.files.contains(&path.as_str()) {
                    return Ok(
                        json!({"untrusted":true,"instance":instance,"path":path,"content":files[path]}),
                    );
                }
                continue;
            }
            if ![meta.name, meta.description]
                .into_iter()
                .chain(meta.actions.iter().copied())
                .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if found.len() == PAGE {
                return Ok(json!({"untrusted":true,"skills":found,"next":req.offset+PAGE}));
            }
            let mut v = json!(meta);
            v["instance"] = json!(instance);
            found.push(v);
        }
    }
    if req.path.is_some() || (req.instance.is_some() && !visible) {
        return Err(Error::Denied);
    }
    Ok(json!({"untrusted":true,"skills":found,"next":null}))
}

pub(super) fn dispatch(db: &mut Connection, token: &str, req: &Search) -> Result<(Value, bool)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authenticate(&tx, token)?;
    let result = search(&tx, &actor, req);
    let scope = req.instance.as_deref().filter(|s| id(s)).unwrap_or("*");
    let doc = req.path.as_deref().filter(|s| root(s).is_ok());
    audit(
        &tx,
        &actor,
        "skills",
        &json!([scope, doc]).to_string(),
        if result.is_ok() { "ok" } else { "rejected" },
    )?;
    tx.commit()?;
    result.map(|v| (v, false))
}
