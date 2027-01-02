use std::process::Command;

pub fn isolated(temp: &tempfile::TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bifrost"));
    cmd.env_clear()
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("TMPDIR", temp.path())
        .env("BIFROST_DATA_DIR", temp.path())
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1");
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", temp.path())
            .env("TEMP", temp.path())
            .env("TMP", temp.path());
        // Winsock requires SystemRoot/SystemDrive on Windows; without it
        // loopback TCP connections fail with WSAEPROVIDERFAILEDINIT (10106).
        for key in ["SystemRoot", "SystemDrive", "WINDIR"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
    }
    // In instrumented CI, keep compiler output in the harness directory.
    // The isolated working directory must remain empty on denied operations.
    if let Some(file) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(file),
        );
    }
    cmd
}
