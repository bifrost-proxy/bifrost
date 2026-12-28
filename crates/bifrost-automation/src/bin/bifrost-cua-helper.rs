//! Dedicated macOS bundle entry point. Keep this independent of the CLI and storage.
#[cfg(any(target_os = "macos", test))]
fn data_dir(
    args: impl Iterator<Item = std::ffi::OsString>,
    default: std::path::PathBuf,
) -> std::path::PathBuf {
    let mut args = args;
    let mut dir = default;
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            if let Some(value) = args.next() {
                dir = value.into();
            }
        } else if let Some(value) = arg.to_str().and_then(|s| s.strip_prefix("--data-dir=")) {
            if !value.is_empty() {
                dir = value.into();
            }
        }
    }
    dir
}

#[cfg(target_os = "macos")]
fn main() -> bifrost_automation::config::Result<()> {
    let default = std::env::var_os("BIFROST_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".bifrost"));
    let dir = data_dir(std::env::args_os().skip(1), default);
    bifrost_automation::computer::macos_helper_app::run_macos_cua_helper_app(&dir)
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), &'static str> {
    Err("Bifrost Computer Use requires macOS")
}

#[test]
fn accepts_launch_services_arguments_and_preserves_defaults() {
    use std::path::Path;
    let parse = |args: &[&str]| data_dir(args.iter().map(Into::into), "fallback".into());
    assert_eq!(parse(&[]), Path::new("fallback"));
    assert_eq!(
        parse(&["__cua-helper", "--data-dir", "a b"]),
        Path::new("a b")
    );
    assert_eq!(
        parse(&["--data-dir=x", "--data-dir=", "--data-dir"]),
        Path::new("x")
    );
}
