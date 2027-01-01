use super::*;
use std::{fs, io::Write, path::Path};

const GUIDE: &str = include_str!("plugin-dev.md");

#[derive(Debug, Subcommand)]
pub(super) enum Dev {
    /// Print the offline authoring contract and test workflow.
    Guide,
    /// Scaffold a personal collection with two interchangeable interfaces.
    New {
        directory: PathBuf,
        #[arg(long)]
        id: String,
    },
    /// Validate schemas, exports and sandboxed source.
    Check { directory: PathBuf },
    /// Execute tests.json as a synthetic member with a zero-based mount.
    Test {
        directory: PathBuf,
        #[arg(long, default_value_t = 0)]
        mount: usize,
    },
}
impl Dev {
    pub(super) fn run(self) -> Result<()> {
        let output = match self {
            Self::Guide => json!({"guide":GUIDE}),
            Self::New { directory, id } => create(&directory, &id)?,
            Self::Check { directory } => verify(directory, None)?,
            Self::Test { directory, mount } => verify(directory, Some(mount))?,
        };
        println!("{output}");
        if output["valid"] == false {
            return Err(BifrostError::Config("plugin example mismatch".into()));
        }
        Ok(())
    }
}
fn verify(dir: PathBuf, mount: Option<usize>) -> Result<Value> {
    let cases = if mount.is_some() {
        let path = dir.join("tests.json");
        let stat = path.symlink_metadata()?;
        if !stat.is_file() || stat.len() > 65536 {
            return Err(BifrostError::Config("invalid tests.json".into()));
        }
        Some(
            serde_json::from_reader(fs::File::open(path)?.take(65537))
                .map_err(|e| BifrostError::Parse(e.to_string()))?,
        )
    } else {
        None
    };
    bifrost_admin::plugins::verify_package(read_package(dir)?, cases, mount.unwrap_or_default())
        .map_err(BifrostError::Config)
}

fn create(dir: &Path, id: &str) -> Result<Value> {
    let manifest = json!({
        "id":id,"title":id,"version":"1.0.0","host":">=0.0.243, <1",
        "permissions":["notes"],"mounts":[["notes"]],
        "data":{"version":1,"fields":{},"initial":{}},
        "collections":{"entries":{"fields":{"owner":"string","text":"string"},"indexes":["owner"],
        "policy":{"owner":"owner","rules":[{"permission":"notes","scope":"own","read":["text"],"write":["text"]}]}}},
        "actions":[
            {"id":"list","mode":"read","permission":"notes","input":{},"example":{},"description":"My notes","output":{"rows":"array"}},
            {"id":"add","mode":"write","permission":"notes","input":{"text":"string"},"example":{"text":"Read"},"description":"Add note","output":{"saved":"boolean"}}],
        "views":[
            {"id":"notes","title":"My notes","kind":"declarative","query":"list","actions":["add"],"components":[
                {"type":"form","action":"add","label":"Add"},
                {"type":"table","field":"rows","columns":["text"],"label":"Notes"}]},
            {"id":"cards","title":"Cards","kind":"react","query":"list","actions":["add"]}]
    });
    let main = r#"({
  list(_, host) {
    return { rows: host.db.query("entries", { limit: 30 }).rows.map(row => ({ text: row.data.text })) };
  },
  add({ text }, host) {
    if (!text.trim() || text.length > 120) throw Error("Invalid note");
    host.db.insert("entries", "entry-" + host.revision, { text: text.trim() });
    return { saved: true };
  }
})
"#;
    let react = r#"function Notes({ data, sdk, actions }) {
  const h = React.createElement;
  const [text, set] = React.useState("");
  const [error, fail] = React.useState("");
  async function add() {
    try { await sdk.run("add", { text }); set(""); fail(""); }
    catch { fail("Could not save"); }
  }
  return h("main", null, h("h1", null, "My notes"),
    actions.includes("add") && h("div", null,
      h("input", { value:text, onChange:e=>set(e.target.value), "aria-label":"Note" }),
      h("button", { onClick:add, disabled:!text.trim() }, "Add")),
    h("p", { role:"alert" }, error),
    data.rows.map((row,i)=>h("p",{key:i},row.text)));
}
Bifrost.mount(Notes);
"#;
    let tests = json!([
        {"action":"list","input":{},"expect":{"rows":[]}},
        {"action":"add","input":{"text":"Read"},"expect":{"saved":true}},
        {"action":"list","input":{},"expect":{"rows":[{"text":"Read"}]}}
    ]);
    let package = json!({"manifest":manifest,"script":main,"react":react});
    bifrost_admin::plugins::verify_package(package, None, 0).map_err(BifrostError::Config)?;
    if !dir.exists() {
        fs::create_dir(dir)?;
    }
    if !dir.symlink_metadata()?.is_dir() || fs::read_dir(dir)?.next().is_some() {
        return Err(BifrostError::Config("expected an empty directory".into()));
    }
    let pretty =
        |v: &Value| serde_json::to_string_pretty(v).map_err(|e| BifrostError::Parse(e.to_string()));
    for (name, source) in [
        ("manifest.json", pretty(&manifest)?),
        ("main.js", main.into()),
        ("view.js", react.into()),
        ("tests.json", pretty(&tests)?),
        ("README.md", GUIDE.into()),
    ] {
        fs::File::create_new(dir.join(name))?.write_all(source.as_bytes())?;
    }
    Ok(json!({"created":id,"next":"bifrost plugin dev test <directory>"}))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_commands_propagate_invalid_or_oversized_examples() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("daily");
        Dev::Guide.run().unwrap();
        Dev::New {
            directory: directory.clone(),
            id: "daily".into(),
        }
        .run()
        .unwrap();
        Dev::Check {
            directory: directory.clone(),
        }
        .run()
        .unwrap();
        let test = || {
            Dev::Test {
                directory: directory.clone(),
                mount: 0,
            }
            .run()
        };
        test().unwrap();
        let path = directory.join("tests.json");
        fs::write(
            &path,
            r#"[{"action":"list","input":{},"expect":{"rows":[1]}}]"#,
        )
        .unwrap();
        assert!(
            matches!(test(), Err(BifrostError::Config(message)) if message == "plugin example mismatch")
        );
        fs::write(path, vec![b' '; 65_537]).unwrap();
        assert!(
            matches!(test(), Err(BifrostError::Config(message)) if message == "invalid tests.json")
        );
    }

    #[test]
    fn scaffold_is_private_and_repeatable() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("notes");
        assert!(create(&dir, "bad/id").is_err());
        create(&dir, "daily").unwrap();
        assert!(create(&dir, "daily").is_err());
        assert_eq!(verify(dir.clone(), None).unwrap()["valid"], true);
        assert!(verify(dir.clone(), Some(1)).is_err());
        assert_eq!(verify(dir.clone(), Some(0)).unwrap()["passed"], 3);
        assert_eq!(verify(dir.clone(), Some(0)).unwrap()["passed"], 3);
        fs::write(
            dir.join("tests.json"),
            r#"[{"action":"list","input":{},"expect":{}}]"#,
        )
        .unwrap();
        assert_eq!(verify(dir.clone(), Some(0)).unwrap()["case"], 1);
        fs::write(dir.join("tests.json"), "bad").unwrap();
        assert!(verify(dir, Some(0)).is_err());
    }
}
