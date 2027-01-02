use super::*;
use serde::Serialize;
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Debug, Subcommand, Serialize)]
#[serde(tag = "command", rename_all = "lowercase")]
pub(super) enum Space {
    /// Show members, roles, bindings and resource exceptions
    List {},
    /// Grant a role access to all instances of this plugin in one space
    Role {
        space: String,
        role: String,
        plugin: String,
        #[arg(long, value_delimiter = ',', required = true)]
        permissions: Vec<String>,
    },
    /// Remove a role's grant for this plugin
    Unrole {
        space: String,
        role: String,
        plugin: String,
    },
    /// Add or reassign a local space member
    Assign {
        space: String,
        subject: String,
        role: String,
    },
    /// Remove membership, bindings and exceptions
    Remove { space: String, subject: String },
    /// Preview linking a verified provider identity. No access until confirmed.
    Bind {
        space: String,
        subject: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        member: String,
    },
    /// Confirm a preview within five minutes. Protect the returned member token.
    Confirm { challenge: String },
    /// Revoke one provider binding and its derived leases
    Unbind { binding: String },
    /// Replace the role's grant for a specific instance, deny, or restore inheritance
    #[command(group(clap::ArgGroup::new("policy").required(true).args(["permissions","deny","inherit"])))]
    Override {
        space: String,
        subject: String,
        instance: String,
        #[arg(long,value_delimiter=',',num_args=1..)]
        permissions: Vec<String>,
        #[arg(long)]
        #[serde(skip)]
        deny: bool,
        #[arg(long)]
        #[serde(skip)]
        inherit: bool,
    },
}
impl Space {
    pub(super) fn body(&self) -> Value {
        let mut v = json!(self);
        v["op"] = json!("space");
        if matches!(self, Self::Override { inherit: true, .. }) {
            v["permissions"] = Value::Null
        }
        v
    }
}

pub(super) fn read_skills(dir: &Path) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let root = dir.join("skills");
    match root.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Ok(m) if m.is_dir() => {}
        _ => return Err(BifrostError::Config("expected a skills directory".into())),
    }
    let mut pending = vec![(root, "skills".to_owned(), 0)];
    let mut count = 0;
    let mut size = 0;
    while let Some((path, prefix, depth)) = pending.pop() {
        for item in fs::read_dir(path)? {
            let item = item?;
            let kind = item.file_type()?;
            count += 1;
            let invalid = || BifrostError::Config("invalid skills directory entry or size".into());
            let name = item.file_name().into_string().map_err(|_| invalid())?;
            if count > 96 || name.contains(['/', '\\']) {
                return Err(invalid());
            }
            let key = format!("{prefix}/{name}");
            let allow_txt = prefix.ends_with("/templates");
            let valid_file = name.ends_with(".md") || (allow_txt && name.ends_with(".txt"));
            if kind.is_dir() && depth < 2 {
                pending.push((item.path(), key, depth + 1));
            } else if kind.is_file() && valid_file && files.len() < 32 {
                let mut body = String::new();
                fs::File::open(item.path())?
                    .take(32769)
                    .read_to_string(&mut body)?;
                size += body.len();
                if body.len() > 32768 || size > 131072 {
                    return Err(invalid());
                }
                files.insert(key, body);
            } else {
                return Err(invalid());
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Test {
        #[command(subcommand)]
        command: Space,
    }
    #[test]
    fn plugin_override_requires_explicit_policy() {
        for args in [
            "",
            "--deny --inherit",
            "--deny --permissions browse",
            "--permissions",
        ] {
            assert!(Test::try_parse_from(
                format!("space override demo me lab {args}").split_whitespace()
            )
            .is_err());
        }
        for (args, expected) in [
            ("--deny", json!([])),
            ("--inherit", Value::Null),
            ("--permissions browse,paint", json!(["browse", "paint"])),
        ] {
            let command =
                Test::parse_from(format!("space override demo me lab {args}").split_whitespace())
                    .command;
            assert_eq!(
                command.body(),
                json!({"op":"space","command":"override","space":"demo","subject":"me","instance":"lab","permissions":expected})
            );
        }
    }
    #[test]
    fn plugin_directory_reads_only_bounded_skill_files() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join("skills");
        fs::create_dir_all(skills.join("templates")).unwrap();
        fs::write(
            skills.join("SKILL.md"),
            "---\nname: sample\ndescription: sample skill\n---\n# Sample\n",
        )
        .unwrap();
        fs::write(skills.join("templates/note.txt"), "TITLE:\nBODY:\n").unwrap();
        fs::write(skills.join("templates/guide.md"), "# Guide\n").unwrap();
        let loaded = read_skills(dir.path()).unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(loaded.contains_key("skills/templates/note.txt"));
        assert!(loaded.contains_key("skills/templates/guide.md"));

        // Executable script files inside templates/ must still be rejected.
        fs::write(skills.join("templates/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        assert!(read_skills(dir.path()).is_err());
    }
    #[test]
    fn plugin_directory_reads_only_bounded_skill_files_existing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        assert!(read_skills(dir).unwrap().is_empty());
        fs::create_dir_all(dir.join("skills/s/references")).unwrap();
        let file = dir.join("skills/s/references/read.md");
        fs::write(&file, "ok").unwrap();
        assert_eq!(
            read_skills(dir).unwrap()["skills/s/references/read.md"],
            "ok"
        );
        fs::write(&file, "a".repeat(32769)).unwrap();
        assert!(read_skills(dir).is_err());
        fs::remove_file(&file).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir, &file).unwrap();
            assert!(read_skills(dir).is_err());
            fs::remove_file(&file).unwrap();
            fs::remove_dir_all(dir.join("skills")).unwrap();
            std::os::unix::fs::symlink(dir, dir.join("skills")).unwrap();
            assert!(read_skills(dir).is_err());
        }
    }
    #[test]
    fn plugin_skill_pack_reads_without_main_js() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("manifest.json"),
            r#"{"id":"ops","title":"Ops","version":"1.0.0","host":">=0.0.243, <1","kind":"skill_pack","scope":"global"}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("skills/templates")).unwrap();
        fs::write(
            dir.path().join("skills/SKILL.md"),
            "---\nname: ops\ndescription: Ops guide\n---\n# Ops\n",
        )
        .unwrap();
        fs::write(dir.path().join("skills/templates/t.txt"), "TEMPLATE\n").unwrap();
        let pkg = read_package(dir.path().to_path_buf()).unwrap();
        assert_eq!(pkg["script"], "");
        assert_eq!(pkg["manifest"]["kind"], "skill_pack");
        assert!(pkg["skills"]["skills/templates/t.txt"].is_string());
    }
    #[tokio::test]
    async fn plugin_mcp_does_not_manage_members() {
        assert_eq!(
            mcp(json!({"op":"space","command":"list"}))
                .await
                .unwrap_err(),
            "unsupported plugin operation"
        );
    }
}
