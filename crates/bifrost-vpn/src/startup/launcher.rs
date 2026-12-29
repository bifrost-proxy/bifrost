//! Only a fixed native operation crosses the OS authorization boundary.
//! Never accept a program, arguments, profile or password from the page.
use super::*;

fn authorize(os: &str, exe: &Path) -> Process {
    match os {
        "macos" => {
            let mut p = Process::new("/usr/bin/osascript");
            p.args([
                "-e",
                r#"on run argv
set appPath to quoted form of (item 1 of argv)
return do shell script (appPath & " vpn service setup") with administrator privileges
end run"#,
            ])
            .arg(exe);
            p
        }
        "windows" => {
            let mut p = Process::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
            p.env("BIFROST_VPN_EXECUTABLE",exe)
                .args(["-NoProfile","-NonInteractive","-Command",
                    "$ErrorActionPreference='Stop'; $p=Start-Process -FilePath $env:BIFROST_VPN_EXECUTABLE -ArgumentList 'vpn','service','setup' -Verb RunAs -PassThru -Wait; exit $p.ExitCode"]);
            p
        }
        _ => {
            let mut p = Process::new("/usr/bin/pkexec");
            p.arg(exe).args(["vpn", "service", "setup"]);
            p
        }
    }
}

fn browser(os: &str, url: &str) -> io::Result<Process> {
    let uri = url.trim();
    let Some((port, token)) = uri
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.split_once("/#"))
    else {
        return Err(invalid("Missing manager address"));
    };
    if port.parse::<u16>().unwrap_or(0) == 0 || uuid::Uuid::try_parse(token).is_err() {
        return Err(invalid("Invalid manager address"));
    }
    let mut p = Process::new(match os {
        "macos" => "/usr/bin/open",
        "windows" => r"C:\Windows\explorer.exe",
        _ => "/usr/bin/xdg-open",
    });
    p.arg(uri);
    Ok(p)
}

fn launch(url: &str) -> io::Result<()> {
    let mut p = browser(std::env::consts::OS, url)?;
    if cfg!(windows) {
        p.spawn()?;
    } else if !p.status()?.success() {
        return Err(invalid("Cannot open the default browser"));
    }
    Ok(())
}

fn authorized(
    output: std::process::Output,
    os: &str,
    open_browser: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    if !output.status.success() {
        return Err(invalid(
            "Authorization cancelled or system manager unavailable",
        ));
    }
    if os != "windows" {
        open_browser(&String::from_utf8_lossy(&output.stdout))?;
    }
    Ok(())
}

pub(crate) async fn open() -> io::Result<()> {
    tokio::task::spawn_blocking(|| {
        let os = std::env::consts::OS;
        let output = authorize(os, &std::env::current_exe()?).output()?;
        authorized(output, os, launch)
    })
    .await
    .map_err(io::Error::other)?
}

// Do not overwrite an installed service when reopening the dashboard.
pub(super) async fn setup() -> io::Result<String> {
    let dir = root().join("vpn");
    let registered = if cfg!(windows) {
        Process::new(r"C:\Windows\System32\schtasks.exe")
            .args(["/Query", "/TN", ID])
            .output()?
            .status
            .success()
    } else {
        Path::new(registration_path()).try_exists()?
    };
    if !registered {
        install(&root())?;
    }
    let url = wait_for_manager(&dir).await?;
    if cfg!(windows) {
        launch(&url)?;
        return Ok(String::new());
    }
    Ok(url)
}

async fn wait_for_manager(dir: &Path) -> io::Result<String> {
    for _ in 0..100 {
        if let Ok(url) = control::manager::url(dir) {
            if let Ok(state) = control::manager::cli(Command::State, dir).await {
                if serde_json::from_str::<serde_json::Value>(&state)?["manager_online"] == true {
                    return Ok(url);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(invalid("System VPN manager did not start"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launchers_only_accept_internal_targets() {
        let app = &std::env::temp_dir().join("a b'c");
        for os in ["macos", "windows", "linux"] {
            let p = authorize(os, app);
            if os == "windows" {
                assert!(p.get_envs().any(|(_, v)| v == Some(app.as_os_str())));
            } else {
                assert!(p.get_args().any(|x| x == app.as_os_str()));
            }
            let url = format!("http://127.0.0.1:1234/#{}", uuid::Uuid::new_v4());
            assert_eq!(
                browser(os, &url).unwrap().get_args().next().unwrap(),
                url.as_str()
            );
            for bad in [
                "https://other",
                "http://127.0.0.1:0/#bad",
                "http://127.0.0.1:42/#oops",
            ] {
                assert!(browser(os, bad).is_err());
            }
        }
    }
    #[test]
    fn only_open_after_consent() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let output = |status| std::process::Output {
            status: std::process::ExitStatus::from_raw(status),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        authorized(output(0), "windows", |_| panic!("opened twice")).unwrap();
        assert!(authorized(output(256), "macos", |_| panic!("cancelled")).is_err());
        assert!(authorized(output(0), "linux", |s| browser("linux", s).map(drop)).is_err());
        let mut success = output(0);
        let url = format!("http://127.0.0.1:1234/#{}", uuid::Uuid::new_v4());
        success.stdout = format!("{url}\n").into_bytes();
        authorized(success, "macos", |s| {
            assert_eq!(
                browser("macos", s)?.get_args().next().unwrap(),
                url.as_str()
            );
            Ok(())
        })
        .unwrap();
    }

    #[tokio::test]
    async fn wait_for_service() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
        tokio::select! {
            r=control::manager::run(&dir,true)=>panic!("{r:?}"),
            _=async {let link=wait_for_manager(&dir).await.unwrap(); assert_eq!(link,control::manager::url(&dir).unwrap());}=>{}
        }
    }
}
