//! Offline CLI only. No HTTP service, persistent identity, external worker or job pump.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Example {
    action: String,
    input: Value,
    expect: Value,
}

/// Validate a local package, optionally exercising an explicit sequence as a
/// synthetic member in a disposable database. No operation is read from disk
/// other than declared action inputs and expected outputs.
pub fn verify_package(
    value: Value,
    examples: Option<Value>,
    mount: usize,
) -> std::result::Result<Value, String> {
    verify(value, examples, mount).map_err(|e| e.to_string())
}

fn verify(value: Value, examples: Option<Value>, mount: usize) -> Result<Value> {
    let package: Package = serde_json::from_value(value)?;
    records::require_scopes(&package.manifest)?;
    package.validate()?;
    let plugin = package.manifest.id.clone();
    let version = package.manifest.version.clone();
    let digest = blake3::hash(encode(&package)?.as_bytes())
        .to_hex()
        .to_string();
    let pairs: Vec<_> = package
        .manifest
        .views
        .iter()
        .filter_map(|v| {
            v.paired_tree
                .as_ref()
                .map(|target| json!({"react":v.id,"tree":target,"query":v.query}))
        })
        .collect();
    let Some(cases) = examples else {
        return Ok(
            json!({"valid":true,"plugin":plugin,"version":version,"digest":digest,"pairs":pairs}),
        );
    };
    let tests: Vec<Example> = serde_json::from_value(cases)?;
    ensure((1..=32).contains(&tests.len()), "expected 1–32 test cases")?;
    let permissions = package
        .manifest
        .mounts
        .get(mount)
        .ok_or(Error::Invalid("unknown test mount"))?
        .clone();
    let temp = tempfile::tempdir().map_err(|_| Error::Invalid("temporary database unavailable"))?;
    let owner = access::initialize(temp.path())?.0;
    let mut db = open(temp.path())?;
    let instance = "sample";
    dispatch(
        &mut db,
        &owner,
        Op::Install {
            package: Box::new(package),
            confirm_permissions: false,
            replace_digest: None,
        },
    )?;
    dispatch(
        &mut db,
        &owner,
        Op::Create {
            plugin: plugin.clone(),
            instance: instance.into(),
            space: "lab".into(),
        },
    )?;
    let (grant, _) = dispatch(
        &mut db,
        &owner,
        Op::Mount {
            instance: instance.into(),
            member: "tester".into(),
            provider: "local".into(),
            permissions,
        },
    )?;
    let member = grant["token"].as_str().ok_or(Error::Denied)?;
    let pkg = super::package(&db, &plugin)?;
    for (i, case) in tests.iter().enumerate() {
        let action = pkg.manifest.action(&case.action)?;
        let (receipt, _) = actions::run(
            &mut db,
            member,
            actions::Call {
                instance: instance.into(),
                action: case.action.clone(),
                input: case.input.clone(),
                key: (action.mode == Mode::Write).then(|| format!("case-{i}")),
                generation: None,
                revision: None,
            },
        )?;
        if case.expect != receipt["output"] {
            return Ok(
                json!({"valid":false,"case":i+1,"action":case.action,"actual":receipt["output"],"expected":case.expect}),
            );
        }
    }
    let actor = authenticate(&db, member)?;
    let detail = access::describe(&db, &actor, instance)?;
    let mut reports = Vec::new();
    for view in detail["views"].as_array().ok_or(Error::Denied)? {
        if view["kind"] == "tree" {
            let receipt = query_view(
                &mut db,
                member,
                instance,
                view["id"].as_str().ok_or(Error::Denied)?,
                None,
            )?;
            let analysis = components::inspect(&receipt["output"]["tree"])?;
            reports.push(json!({"view":view["id"],"analysis":analysis}));
        }
    }
    Ok(
        json!({"valid":true,"plugin":plugin,"passed":tests.len(),"isolated":true,"reports":reports,"version":version,"digest":digest,"mount":mount,"pairs":pairs}),
    )
}
