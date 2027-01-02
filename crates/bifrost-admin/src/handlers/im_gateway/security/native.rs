//! A fresh, private project per grant. No login, app-server, tools, model,
//! shell from the prompt, or resume. Only the sandbox CLI sees this profile.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

const CODEX: &str = "/opt/homebrew/bin/codex";
const PROFILE: &str = "bifrost-dev";
const LIMIT: usize = 32768;

pub(super) struct Workspace {
    root: tempfile::TempDir,
    cli: PathBuf,
    codex: PathBuf,
}

#[derive(Debug, PartialEq)]
pub(super) enum Operation<'a> {
    New,
    Check,
    Test,
    Write(&'a str, &'a str),
    Read(&'a str),
}

pub(super) fn parse<'a>(text: &'a str, project: &str) -> Option<Operation<'a>> {
    let (cmd, rest) = text.split_once(' ')?;
    if rest == project {
        return match cmd {
            "开发创建" => Some(Operation::New),
            "开发检查" => Some(Operation::Check),
            "开发测试" => Some(Operation::Test),
            _ => None,
        };
    }
    let (name, rest) = rest.split_once(' ')?;
    let (file, content) = rest
        .split_once('\n')
        .map_or((rest, None), |(f, c)| (f, Some(c)));
    if name != project || !matches!(file, "manifest.json" | "main.js" | "view.js" | "tests.json") {
        return None;
    }
    match (cmd, content) {
        ("开发写入", Some(c)) if !c.is_empty() && c.len() <= LIMIT && !c.contains('\0') => {
            Some(Operation::Write(file, c))
        }
        ("开发查看", None) => Some(Operation::Read(file)),
        _ => None,
    }
}

pub(super) async fn probe() -> bool {
    let Ok(cli) = std::env::current_exe() else {
        return false;
    };
    if !cfg!(target_os = "macos") || cli.file_name().is_none_or(|v| v != "bifrost") {
        return false;
    }
    Workspace::verified(cli).await.is_some()
}

impl Workspace {
    fn project(&self) -> PathBuf {
        self.root.path().join("project")
    }

    pub(super) async fn verified(cli: PathBuf) -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let root = tempfile::Builder::new()
            .prefix("bifrost-private-")
            .tempdir()
            .ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).ok()?;
        }
        let home = root.path().join("runner");
        fs::create_dir(&home).ok()?;
        let this = Self {
            root,
            cli: cli.canonicalize().ok()?,
            codex: Path::new(CODEX).canonicalize().ok()?,
        };
        let project = this.project();
        fs::create_dir_all(project.join("tmp")).ok()?;
        let path = serde_json::to_string(this.cli.to_str()?).ok()?;
        fs::write(
            home.join("config.toml"),
            format!(
                r#"default_permissions = "bifrost-dev"
[permissions.bifrost-dev.filesystem]
":minimal" = "read"
{path} = "read"
[permissions.bifrost-dev.filesystem.":workspace_roots"]
"." = "write"
[permissions.bifrost-dev.network]
enabled = false
"#
            ),
        )
        .ok()?;
        let version = this.command().arg("--version").output();
        let out = tokio::time::timeout(Duration::from_secs(4), version)
            .await
            .ok()?
            .ok()?;
        if !out.status.success() || out.stdout != b"codex-cli 0.180.0\n" {
            return None;
        }
        fs::write(home.join("canary"), "isolated").ok()?;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port().to_string();
        // Both controls must work before a denial counts as evidence.
        std::net::TcpStream::connect(listener.local_addr().ok()?).ok()?;
        listener.accept().ok()?;
        listener.set_nonblocking(true).ok()?;
        this.run(Path::new("/bin/sh"), &["-c", r#"
            test -x /usr/bin/nc && test -x /bin/cat && echo ok > check && test "$(/bin/cat check)" = ok || exit 1
            /bin/cat ../runner/canary >/dev/null 2>&1 && exit 2
            (echo bad > ../outside) 2>/dev/null && exit 3
            /usr/bin/nc -z -w 1 127.0.0.1 "$1" && exit 4
            test -z "$OPENAI_API_KEY$GITHUB_TOKEN$SSH_AUTH_SOCK"
        "#, "check", &port]).await?;
        if this.root.path().join("outside").exists() || listener.accept().is_ok() {
            return None;
        }
        Some(this)
    }

    fn command(&self) -> Command {
        let home = self.root.path().join("runner");
        let project = self.project();
        let tmp = project.join("tmp");
        let mut c = Command::new(&self.codex);
        c.env_clear()
            .env("HOME", &home)
            .env("CODEX_HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &tmp)
            .env("BIFROST_DISABLE_TRAY", "1")
            .env("BIFROST_DATA_DIR", tmp.join("data"))
            .current_dir(project)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        c
    }

    async fn run(&self, program: &Path, args: &[&str]) -> Option<Vec<u8>> {
        self.run_input(program, args, None).await
    }

    async fn run_input(
        &self,
        program: &Path,
        args: &[&str],
        input: Option<&str>,
    ) -> Option<Vec<u8>> {
        let mut cmd = self.command();
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        cmd.args(["sandbox", "-P", PROFILE, "-C"])
            .arg(self.project())
            .arg("--")
            .arg(program)
            .args(args)
            .stderr(Stdio::null())
            .stdout(Stdio::piped());
        tokio::time::timeout(Duration::from_secs(15), async {
            use tokio::io::AsyncReadExt;
            let mut child = cmd.spawn().ok()?;
            if let Some(data) = input {
                use tokio::io::AsyncWriteExt;
                child.stdin.take()?.write_all(data.as_bytes()).await.ok()?;
            }
            let mut bytes = Vec::new();
            child
                .stdout
                .take()?
                .take(65537)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
            if bytes.len() > 65536 || !child.wait().await.ok()?.success() {
                return None;
            }
            Some(bytes)
        })
        .await
        .ok()?
    }

    pub(super) async fn execute(&self, project: &str, op: Operation<'_>) -> Option<String> {
        let cli = self.cli.to_str()?;
        match op {
            Operation::Read(file) => {
                let bytes = self
                    .run(Path::new("/bin/cat"), &[&format!("package/{file}")])
                    .await?;
                let s = String::from_utf8(bytes).ok()?;
                if s.len() > LIMIT {
                    return None;
                }
                return Some(format!("{file}\n{s}"));
            }
            Operation::Write(file, body) => {
                // Never put user code in argv, a shell program or the environment.
                self.run_input(
                    Path::new("/bin/sh"),
                    &["-c", r#"/bin/cat > "package/$1""#, "replace", file],
                    Some(body),
                )
                .await?;
            }
            Operation::New => {
                self.run(
                    Path::new(cli),
                    &["plugin", "dev", "new", "package", "--id", project, "--json"],
                )
                .await?;
            }
            Operation::Check | Operation::Test => {
                let verb = if op == Operation::Check {
                    "check"
                } else {
                    "test"
                };
                self.run(
                    Path::new(cli),
                    &["plugin", "dev", verb, "package", "--json"],
                )
                .await?;
            }
        }
        Some("隔离项目操作成功。未安装或授权插件。".into())
    }
}

// Unit contract for the launcher protocol only. The platform sandbox and its
// denial probes are verified separately by verified_native_manager_turn.
#[cfg(all(test, unix))]
#[tokio::test]
async fn project_runner_checks_argv_io_and_result_bounds() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let codex = root.path().join("launcher");
    fs::create_dir_all(root.path().join("project/tmp")).unwrap();
    fs::create_dir_all(root.path().join("runner")).unwrap();
    fs::write(
        &codex,
        r#"#!/bin/sh
set -eu
test "$1 $2 $3 $4" = "sandbox -P bifrost-dev -C"
test "$6" = "--"
test "$HOME" = "$CODEX_HOME"
test "$BIFROST_DATA_DIR" = "$TMPDIR/data"
test -z "${BIFROST_MAILBOX_CAPABILITY:-}${BIFROST_MANAGER_TASK_ID:-}${BIFROST_PLUGIN_TOKEN:-}"
shift 6
case "$1" in
  /test/cli)
    test "$2 $3" = "plugin dev"
    test "$5" = "package"
    case "$4" in
      new) test "$6 $7 $8" = "--id journal --json"; mkdir package;;
      check) test "$6" = "--json"; test -s package/main.js;;
      test) test "$6" = "--json"; test -s package/tests.json;;
      *) exit 1;;
    esac;;
  /bin/cat|/bin/sh) exec "$@";;
  *) exit 1;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let w = Workspace {
        root,
        codex,
        cli: "/test/cli".into(),
    };
    let run = |op| w.execute("journal", op);
    assert!(run(Operation::New).await.is_some());
    assert!(run(Operation::Check).await.is_none());
    let data = "$(echo script)\n[1,2]";
    assert!(run(Operation::Write("main.js", data)).await.is_some());
    assert_eq!(
        run(Operation::Read("main.js")).await.unwrap(),
        format!("main.js\n{data}")
    );
    assert!(run(Operation::Check).await.is_some());
    assert!(run(Operation::Test).await.is_none());
    assert!(run(Operation::Write("tests.json", "[]")).await.is_some());
    assert!(run(Operation::Test).await.is_some());
    for size in [32769, 65537] {
        fs::write(w.project().join("package/view.js"), vec![b'A'; size]).unwrap();
        assert!(run(Operation::Read("view.js")).await.is_none());
    }
}
